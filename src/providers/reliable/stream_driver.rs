//! Streaming failover driver for the reliable provider: runs a streaming
//! request across the candidate list, retries a failed candidate within its
//! budget before falling back, and forwards the chosen stream to the caller.

use super::super::Provider;
use super::super::circuit_breaker::{self, BreakerOutcome, BreakerParams, ChainLease, CircuitBreakerRegistry};
use super::super::rate_limit::{self, RateLimitGate};
use super::super::traits::{StreamChunk, StreamOptions, StreamResult};
use super::classify::{
    StreamFailureClass, classify_stream_error, skips_in_place_retry, stream_error_is_tool_schema_refusal,
    stream_retry_kind,
};
use super::retry_policy::{
    ChainPasses, ProviderWaitLimitReached, RetryCounts, RetrySettings, Standing, hint_over_wait_cap,
    notice_wait_over_cap, wait_over_cap_message,
};
use super::retry_wait::{notice_fallback, notice_retry, wait_class_of, wait_out, wait_out_gate};
use super::wait::{parse_stream_retry_after_ms, plan_wait_from_hint, wait_class_wait_ms};
use super::{RefusedCandidates, circuit_reason, complete_circuit};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt};
use crate::providers::retry_notice::{ProviderRetryClass, ProviderWaitClass, candidate_label};
use crate::security::redaction::redact_provider_text;
use futures_util::{StreamExt, stream};
use std::sync::Arc;
use std::time::Duration;

/// One candidate (provider, model) pair for a streaming request.
pub(super) struct StreamAttempt {
    pub(super) circuit_breaker: Option<(Arc<CircuitBreakerRegistry>, BreakerParams)>,
    pub(super) _lease: Option<Arc<ChainLease>>,
    pub(super) provider_name: Arc<str>,
    /// Refusals and the rate-limit cool-down are keyed by this
    /// ([`member_key`]), never by the display name.
    pub(super) member_key: Arc<str>,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) model: String,
}

/// Drive a streaming request across the candidate list with failover.
///
/// `build_stream` creates the per-attempt provider stream from owned request
/// data. The driver:
/// 1. Tries candidates in order, buffering the first chunk of each. Before each
///    attempt it observes the shared [`RateLimitGate`], so a 429 seen by any
///    other in-flight request defers this one too.
/// 2. If the first chunk is a recoverable error (rate-limited or retryable),
///    backs off and retries the **same** provider/model by its
///    [`RetryKind`](super::retry_policy::RetryKind) before considering
///    fallback. A rate limit or an overload is waited out: the upstream's
///    `Retry-After` uncut, else the wait schedule, without a count when no
///    other candidate can take the request. While alternatives remain it
///    gets short retries and the chain moves on, coming back on a later pass
///    ([`ChainPasses`]) after its cool-down. Every wait is interruptible via
///    `tx.closed()`, so a cancelled turn ends it at once.
/// 3. Otherwise, if the first chunk is an error that
///    [allows fallback](StreamFailureClass::allows_fallback) and another viable
///    candidate remains, moves on (context-overflow only falls back to a
///    *different* model). A tool-schema refusal also moves on, and its
///    member and model are skipped from then on, as on the buffered path.
///    Otherwise the error is surfaced.
/// 4. Once content has started, forwards the remaining chunks verbatim — a
///    mid-content error is never swallowed (switching providers would corrupt
///    the already-emitted response). FIX-P0-33: mid-stream **resume** (retrying
///    a different provider after partial content) is intentionally NOT done
///    here — see the `emitted_content` branch below.
pub(super) fn drive_streaming_fallback<F>(
    attempts: Vec<StreamAttempt>,
    temperature: f64,
    options: StreamOptions,
    settings: RetrySettings,
    gate: Arc<RateLimitGate>,
    build_stream: F,
) -> stream::BoxStream<'static, StreamResult<StreamChunk>>
where
    F: Fn(&Arc<dyn Provider>, &str, f64, StreamOptions) -> stream::BoxStream<'static, StreamResult<StreamChunk>>
        + Send
        + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);

    // The spawned task does not inherit the turn's task-locals: the turn's
    // provider wait sink is captured here, where the turn creates the
    // stream, and installed around the task.
    let turn_wait_sink = crate::runtime::operator_notice::turn_wait_sink();
    let closed_tx = tx.clone();
    let task = async move {
        let total = attempts.len();
        // The last failure that was not a tool-schema refusal, and the last
        // refusal. A refusal is surfaced only when no tried candidate failed
        // for another reason, as on the buffered path (D-069 L-1).
        let mut last_error: Option<super::super::traits::StreamError> = None;
        let mut last_refusal: Option<super::super::traits::StreamError> = None;
        let mut attempt_seq = 0_u32;
        let mut refused = RefusedCandidates::default();
        let mut circuit_refusals = Vec::new();
        let RetrySettings {
            max_retries,
            base_backoff_ms,
            wait_limit,
        } = settings;
        let mut passes = ChainPasses::new(wait_limit);

        loop {
            for (index, attempt) in attempts.iter().enumerate() {
                let candidate = (index, 0);
                if !passes.includes(candidate) || refused.contains(&attempt.member_key, &attempt.model) {
                    continue;
                }
                let is_last = index + 1 == total;
                let standing = passes.standing(candidate, is_last);
                let label = candidate_label(&attempt.provider_name, &attempt.model);
                // For context overflow, only a *different* model is worth trying.
                let next_model_differs = attempts.get(index + 1).is_some_and(|next| next.model != attempt.model);

                // Pre-content retry budget for the *same* candidate. FIX-P0-33: a
                // rate-limit error with a Retry-After hint earns an in-place retry
                // (after sleeping) before we fall back to the next candidate.
                if attempt_seq > 0 {
                    notice_fallback(&attempt.provider_name, &attempt.model);
                }
                let mut backoff_ms = base_backoff_ms;
                let mut retries = RetryCounts::default();
                // Whether this candidate was throttled at least once, so recovery /
                // give-up land in the rate-limit counters rather than being lost.
                let mut rate_limited_seen = false;

                'candidate: loop {
                    // The shared cool-down is waited out before the circuit is
                    // asked, so no attempt permit is held while waiting.
                    tokio::select! {
                        () = tx.closed() => return,
                        result = wait_out_gate(&gate, &mut passes, &attempt.member_key, &attempt.provider_name, &attempt.model) => if let Err(limit) = result { return send_wait_limit(&tx, limit, last_error.as_ref()).await; }
                    }
                    let mut permit = match &attempt.circuit_breaker {
                        Some((registry, params)) => match registry.admit(&attempt.member_key, *params) {
                            Ok(permit) => permit,
                            Err(ms) => {
                                if max_retries > 0 {
                                    let (retry, wait) = retries.record_circuit_wait(ms);
                                    if standing == Standing::Sole {
                                        // The only candidate left waits for the probe.
                                        tokio::select! {
                                            () = tx.closed() => return,
                                            result = wait_out(&mut passes, ProviderWaitClass::CircuitOpen, retry, wait, &label) => if let Err(limit) = result { return send_wait_limit(&tx, limit, last_error.as_ref()).await; }
                                        }
                                        continue 'candidate;
                                    }
                                    passes.wait_for_pass(candidate, wait, ProviderWaitClass::CircuitOpen);
                                }
                                circuit_refusals.push(format!(
                                    "{}: {}",
                                    crate::security::redaction::redact_provider_text(&attempt.provider_name),
                                    circuit_reason(ms)
                                ));
                                break 'candidate;
                            }
                        },
                        None => None,
                    };
                    attempt_seq = attempt_seq.saturating_add(1);
                    let attempt_started_at = chrono::Utc::now();
                    let mut stream = build_stream(&attempt.provider, &attempt.model, temperature, options.clone());
                    let mut emitted_content = false;
                    let mut success_reported = false;
                    let mut attempt_response_id: Option<String> = None;

                    loop {
                        // Stop as soon as nobody consumes the stream (the turn
                        // ended, for example by the idle guard): dropping the inner
                        // stream lets the provider task release its connection.
                        // Waiting for the next chunk would hold both for as long
                        // as a silent server stays silent.
                        let next = tokio::select! {
                            () = tx.closed() => return,
                            next = stream.next() => next,
                        };
                        let Some(chunk) = next else {
                            break;
                        };
                        match chunk {
                            Ok(mut content) => {
                                complete_circuit(permit.take(), BreakerOutcome::Answered);
                                if !emitted_content && rate_limited_seen {
                                    rate_limit::record_recovered(&attempt.provider_name);
                                }
                                emitted_content = true;
                                if attempt_response_id.is_none() && content.provider_response_id.is_some() {
                                    attempt_response_id = content.provider_response_id.clone();
                                }
                                if content.is_final {
                                    content.route_attempt = Some(ProviderAttempt {
                                        seq: attempt_seq,
                                        provider: attempt.provider_name.to_string(),
                                        model: attempt.model.clone(),
                                        started_at: attempt_started_at,
                                        finished_at: chrono::Utc::now(),
                                        status: AttemptStatus::Success,
                                        error_class: None,
                                        error_message: None,
                                        provider_response_id: attempt_response_id.clone(),
                                    });
                                    content.served_member = Some(attempt.member_key.to_string());
                                    success_reported = true;
                                }
                                if tx.send(Ok(content)).await.is_err() {
                                    return; // Receiver dropped.
                                }
                            }
                            Err(err) => {
                                // Mid-content failure: surface as-is, never switch
                                // providers. FIX-P0-33: post-content mid-stream
                                // resume is a *deliberate* non-goal. Resuming would
                                // require provider-side checkpointing (a resumable
                                // cursor / token offset); blindly re-issuing the
                                // request against another provider or the same one
                                // would duplicate or truncate the already-emitted
                                // text and corrupt the response. We surface the error
                                // to the caller instead of silently degrading.
                                //
                                // Note: `emitted_content` flips to true for ANY
                                // forwarded chunk — including reasoning/thinking and
                                // tool-call chunks, not just visible text. That is a
                                // conservative choice: once anything has been emitted
                                // downstream, a transparent retry is unsafe.
                                if emitted_content {
                                    tracing::warn!(
                                        provider = %redact_provider_text(&attempt.provider_name),
                                        model = %attempt.model,
                                        "Streaming error after content emitted; surfacing without failover (mid-stream resume not supported): {err}"
                                    );
                                    let _ = tx.send(Err(err)).await;
                                    return;
                                }

                                // Pre-content failure: classify and decide.
                                let class = classify_stream_error(&err);
                                // A tool-schema refusal is decided before transport,
                                // so nothing was emitted: like the buffered chain, it
                                // is never retried against this member and model, and
                                // it fails over to the next candidate, which lowers
                                // the schema in its own dialect (D-020 Q2, D-068 (3)).
                                let tool_schema_refusal = stream_error_is_tool_schema_refusal(&err);
                                complete_circuit(
                                    permit.take(),
                                    circuit_breaker::classify(
                                        skips_in_place_retry(&err),
                                        tool_schema_refusal || class != StreamFailureClass::Retryable,
                                    ),
                                );
                                if tool_schema_refusal {
                                    refused.insert(&attempt.member_key, &attempt.model);
                                }
                                let failed_attempt = ProviderAttempt {
                                    seq: attempt_seq,
                                    provider: attempt.provider_name.to_string(),
                                    model: attempt.model.clone(),
                                    started_at: attempt_started_at,
                                    finished_at: chrono::Utc::now(),
                                    status: AttemptStatus::Failed,
                                    error_class: Some(format!("{class:?}").to_ascii_lowercase()),
                                    error_message: Some(err.to_string()),
                                    provider_response_id: None,
                                };
                                if tx.send(Ok(StreamChunk::route_attempt(failed_attempt))).await.is_err() {
                                    return;
                                }

                                // Retry the SAME candidate before rotating, exactly
                                // like the non-streaming loops do.
                                //
                                // This used to be gated on the presence of a
                                // structured `Retry-After` hint, which made the
                                // streaming path strictly weaker than the
                                // non-streaming one: a 429 or 503 from an upstream
                                // that sends no `Retry-After` header (most of them)
                                // got zero retries and, with a single candidate,
                                // killed the turn outright. The hint now only
                                // decides *how long* to wait, never *whether* to
                                // retry. Classes that cannot self-heal
                                // (`NonRetryable`) and context overflow (which only
                                // benefits from a different model) are excluded.
                                let hint_ms = parse_stream_retry_after_ms(&err);
                                let rate_limited = class == StreamFailureClass::RateLimited;
                                if rate_limited {
                                    rate_limit::record_rate_limited(
                                        &attempt.provider_name,
                                        &attempt.model,
                                        true,
                                        hint_ms.is_some(),
                                    );
                                    rate_limited_seen = true;
                                }
                                // Retry decision and schedule depend on the failure kind.
                                let kind = stream_retry_kind(&err, class);
                                let recoverable =
                                    matches!(class, StreamFailureClass::RateLimited | StreamFailureClass::Retryable)
                                        && !skips_in_place_retry(&err);
                                let retry_in_place =
                                    recoverable && retries.may_retry(kind, max_retries, standing, hint_ms);
                                let retry = retries.taken(kind).saturating_add(1);

                                if retry_in_place && kind.is_wait_class() {
                                    let wait = wait_class_wait_ms(retry, backoff_ms, hint_ms);
                                    tracing::warn!(
                                        provider = %redact_provider_text(&attempt.provider_name),
                                        model = %attempt.model,
                                        ?class,
                                        attempt = retry,
                                        wait_ms = wait,
                                        retry_after_ms = hint_ms,
                                        "Provider rate limited or overloaded before content; waiting, then retrying the same provider/model"
                                    );
                                    gate.note_rate_limited(&attempt.member_key, wait);
                                    // Cancelling the turn drops the receiver and ends the wait.
                                    tokio::select! {
                                        () = tx.closed() => return,
                                        result = wait_out(&mut passes, wait_class_of(kind), retry, wait, &label) => if let Err(limit) = result { return send_wait_limit(&tx, limit, Some(&err)).await; }
                                    }
                                    retries.record(kind);
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                    last_error = Some(err);
                                    continue 'candidate;
                                }
                                if retry_in_place {
                                    let wait = plan_wait_from_hint(backoff_ms, hint_ms);
                                    tracing::warn!(
                                        provider = %redact_provider_text(&attempt.provider_name),
                                        model = %attempt.model,
                                        ?class,
                                        retry_after_ms = hint_ms,
                                        wait_ms = wait,
                                        attempt = retry,
                                        "Streaming failure before content; backing off and retrying same provider/model: {err}"
                                    );
                                    notice_retry(retry, ProviderRetryClass::of_stream_error(&err), wait);
                                    // Interruptible sleep: bail out early if the
                                    // receiver has gone away rather than waiting
                                    // out the full backoff for nobody.
                                    tokio::select! {
                                        () = tx.closed() => return,
                                        () = tokio::time::sleep(Duration::from_millis(wait)) => {}
                                    }
                                    retries.record(kind);
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                    last_error = Some(err);
                                    continue 'candidate; // Retry the same candidate.
                                }

                                // A Retry-After past the wait cap is not waited
                                // for at all: this candidate is given up for the
                                // request, and the error names the condition.
                                let over_cap = (recoverable && kind.is_wait_class())
                                    .then(|| hint_ms.zip(hint_over_wait_cap(hint_ms)))
                                    .flatten()
                                    .map(|(hint, cap)| {
                                        notice_wait_over_cap(&attempt.provider_name, &attempt.model, hint, cap);
                                        wait_over_cap_message(
                                            &attempt.provider_name,
                                            &attempt.model,
                                            hint,
                                            cap,
                                            &err.to_string(),
                                        )
                                    });
                                if over_cap.is_none() && recoverable && kind.is_wait_class() {
                                    // Not waited out in place: publish the
                                    // cool-down so concurrent streams defer too,
                                    // and come back on a later pass.
                                    let wait = wait_class_wait_ms(passes.pass_retry(), backoff_ms, hint_ms);
                                    gate.note_rate_limited(&attempt.member_key, wait);
                                    if max_retries > 0 {
                                        passes.wait_for_pass(candidate, wait, wait_class_of(kind));
                                        tracing::warn!(
                                            provider = %redact_provider_text(&attempt.provider_name),
                                            model = %attempt.model,
                                            attempts = retries.total() + 1,
                                            wait_ms = wait,
                                            "Streaming rate limit or overload; moving on, the chain comes back after the cool-down"
                                        );
                                    } else if rate_limited {
                                        rate_limit::record_exhausted(&attempt.provider_name);
                                        tracing::error!(
                                            provider = %redact_provider_text(&attempt.provider_name),
                                            model = %attempt.model,
                                            "Streaming rate limit with provider retries off; abandoning this candidate"
                                        );
                                    }
                                }
                                let err = over_cap.map_or(err, super::super::traits::StreamError::Provider);

                                let can_fallback = !is_last
                                    && (class.allows_fallback() || tool_schema_refusal)
                                    && (class != StreamFailureClass::ContextOverflow || next_model_differs);

                                // A candidate waiting for a later pass can still
                                // answer, so the chain moves on instead of ending.
                                if can_fallback || passes.has_waiting() {
                                    tracing::warn!(
                                        provider = %redact_provider_text(&attempt.provider_name),
                                        model = %attempt.model,
                                        ?class,
                                        "Streaming attempt failed before content; falling back to next candidate: {err}"
                                    );
                                    if tool_schema_refusal {
                                        last_refusal = Some(err);
                                    } else {
                                        last_error = Some(err);
                                    }
                                    break 'candidate; // Try next candidate.
                                }

                                tracing::warn!(
                                    provider = %redact_provider_text(&attempt.provider_name),
                                    model = %attempt.model,
                                    ?class,
                                    "Streaming attempt failed with no viable failover; surfacing: {err}"
                                );
                                // A refusal after another candidate's transient
                                // failure is not what ended the request for good:
                                // the earlier failure is surfaced instead.
                                let surfaced = if tool_schema_refusal {
                                    last_error.take().unwrap_or(err)
                                } else {
                                    err
                                };
                                let _ = tx.send(Err(surfaced)).await;
                                return;
                            }
                        }
                    }

                    // Stream ended. If it produced content, we are done.
                    if emitted_content {
                        if !success_reported {
                            let success = ProviderAttempt {
                                seq: attempt_seq,
                                provider: attempt.provider_name.to_string(),
                                model: attempt.model.clone(),
                                started_at: attempt_started_at,
                                finished_at: chrono::Utc::now(),
                                status: AttemptStatus::Success,
                                error_class: None,
                                error_message: None,
                                provider_response_id: attempt_response_id,
                            };
                            let mut chunk = StreamChunk::route_attempt(success);
                            chunk.served_member = Some(attempt.member_key.to_string());
                            let _ = tx.send(Ok(chunk)).await;
                        }
                        return;
                    }
                    // Empty, error-free stream: treat as a transient failure and try
                    // the next candidate (parity with non-streaming "exhausted, try
                    // next"). Break the per-candidate retry loop either way.
                    complete_circuit(permit.take(), BreakerOutcome::Failure);
                    let empty_attempt = ProviderAttempt {
                        seq: attempt_seq,
                        provider: attempt.provider_name.to_string(),
                        model: attempt.model.clone(),
                        started_at: attempt_started_at,
                        finished_at: chrono::Utc::now(),
                        status: AttemptStatus::Failed,
                        error_class: Some("empty_stream".to_string()),
                        error_message: Some("provider stream ended before emitting content".to_string()),
                        provider_response_id: None,
                    };
                    if tx.send(Ok(StreamChunk::route_attempt(empty_attempt))).await.is_err() {
                        return;
                    }
                    break 'candidate;
                }
            }

            // No answer in this pass: wait for the candidate whose cool-down ends
            // first, then try the waiting candidates again.
            let Some(wait) = passes.next_pass_wait() else {
                break;
            };
            let (class, next_label) = passes
                .next_pass_first()
                .and_then(|((index, _), class)| {
                    let next = attempts.get(index)?;
                    Some((class, candidate_label(&next.provider_name, &next.model)))
                })
                .unwrap_or((ProviderWaitClass::RateLimit, String::new()));
            let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
            let pass_retry = passes.pass_retry();
            tokio::select! {
                () = tx.closed() => return,
                result = wait_out(&mut passes, class, pass_retry, wait_ms, &next_label) => if let Err(limit) = result { return send_wait_limit(&tx, limit, last_error.as_ref()).await; }
            }
            passes.start_next_pass();
        }

        // All candidates exhausted without content. Surface the last failure
        // that was not a refusal if there was one, else the last refusal,
        // otherwise a generic aggregate failure.
        if !circuit_refusals.is_empty() {
            let _ = tx
                .send(Err(super::super::traits::StreamError::Provider(format!(
                    "All streaming providers/models failed; {}",
                    circuit_refusals.join("; ")
                ))))
                .await;
            return;
        }
        let final_err = last_error.or(last_refusal).unwrap_or_else(|| {
            super::super::traits::StreamError::Provider("All streaming providers/models failed".to_string())
        });
        let _ = tx.send(Err(final_err)).await;
    };
    crate::providers::compatible::spawn_until_closed(
        closed_tx,
        crate::runtime::operator_notice::with_turn_wait_sink(turn_wait_sink, task),
    );

    stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) }).boxed()
}

/// End a stream whose request reached the operator's wait limit, naming the
/// failure that was being waited out, as the buffered path lists its attempts.
async fn send_wait_limit(
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    limit: ProviderWaitLimitReached,
    last_error: Option<&super::super::traits::StreamError>,
) {
    let message = last_error.map_or_else(
        || limit.to_string(),
        |error| redact_provider_text(&format!("{limit}. Last failure: {error}")),
    );
    let _ = tx.send(Err(super::super::traits::StreamError::Provider(message))).await;
}
