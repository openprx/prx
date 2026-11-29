//! Liveness of one provider response, judged on body bytes.
//!
//! A provider that sends keep-alives while its model works (SSE comment
//! lines, Anthropic `event: ping`) has shown that it heartbeats; once such a
//! response falls silent for much longer than it ever paused, its upstream
//! has stopped. [`watch`] then ends the byte stream with a retryable timeout
//! ([`stall_error`]), which the existing retry and fallback path handles for
//! that one provider round. A response that never sent two keep-alives is
//! never cut: a model may think for minutes without a byte. Only silence
//! between received bytes is measured; time to the response headers, total
//! response time, tools, approvals and child sessions are never measured.
//!
//! A long silence is also shown to the operator, doubling from
//! `provider_silence_notice_secs`, and the notice ends nothing.

use super::traits::{StreamError, StreamResult};
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use hyper::body::Bytes;
use std::time::Duration;
use tokio::time::Instant;

/// How the body of a response is framed, which decides whether keep-alives
/// can be recognised in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    /// Server-sent events: comment lines and `event: ping` are keep-alives.
    Sse,
    /// A binary or line-delimited JSON body with no keep-alive form (Bedrock
    /// event stream, Ollama NDJSON): the stall watch never arms.
    Opaque,
}

/// The process-wide liveness settings from `[reliability]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LivenessPolicy {
    /// Silence after which an armed response is ended; `None` turns the
    /// stall watch off.
    stall: Option<Duration>,
    /// Reqwest read timeout for provider clients; `None` (the default) sets
    /// none.
    read_timeout: Option<Duration>,
    /// Silence after which the operator is told PRX is still waiting;
    /// `None` shows nothing.
    notice: Option<Duration>,
}

/// Keep-alives a response must send before its silence is judged: a
/// cadence, not a single ping.
const ARMING_KEEPALIVES: u32 = 2;

/// An armed response may stay silent for this many times its longest pause.
const LONGEST_GAP_FACTOR: u32 = 4;

/// Bytes kept from the start of each line, enough to recognise
/// `event: ping` followed by a carriage return.
const LINE_HEAD_CAP: usize = 16;

/// The SSE event line Anthropic sends as its keep-alive.
const PING_EVENT_LINE: &[u8] = b"event: ping";

impl LivenessPolicy {
    /// The policy the config defaults describe; used until the first
    /// configuration is applied.
    const DEFAULT: Self = Self {
        stall: Some(Duration::from_secs(crate::config::schema::DEFAULT_PROVIDER_STALL_SECS)),
        read_timeout: None,
        notice: Some(Duration::from_secs(
            crate::config::schema::DEFAULT_PROVIDER_SILENCE_NOTICE_SECS,
        )),
    };

    /// The policy of `config`; `0` or an unset key turns that part off.
    pub(crate) fn from_reliability(config: &crate::config::ReliabilityConfig) -> Self {
        let seconds = |secs: u64| (secs > 0).then(|| Duration::from_secs(secs));
        Self {
            stall: seconds(config.provider_stall_secs),
            read_timeout: config.provider_read_timeout_secs.and_then(seconds),
            notice: seconds(config.provider_silence_notice_secs),
        }
    }
}

static POLICY: parking_lot::RwLock<LivenessPolicy> = parking_lot::RwLock::new(LivenessPolicy::DEFAULT);

/// The policy in force.
pub(crate) fn current_policy() -> LivenessPolicy {
    *POLICY.read()
}

/// Publish `policy` for every provider response that starts from now on.
/// A changed read timeout drops the cached provider clients, so the next
/// request builds its client with the new timeout.
pub(crate) fn set_policy(policy: LivenessPolicy) {
    let previous = std::mem::replace(&mut *POLICY.write(), policy);
    if previous.read_timeout != policy.read_timeout {
        crate::config::schema::clear_runtime_proxy_client_cache();
    }
}

/// Builder hook for provider clients: the operator's read timeout when
/// `provider_read_timeout_secs` is set, the builder unchanged otherwise.
pub(crate) fn apply_client_policy(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    match current_policy().read_timeout {
        Some(timeout) => builder.read_timeout(timeout),
        None => builder,
    }
}

/// A provider response that stopped sending bytes after it had shown it
/// sends keep-alives. It names the provider label and the silence only.
#[derive(Debug, thiserror::Error)]
#[error("{label}: provider stream stalled, no data for {silent_secs} s after keep-alives")]
pub(crate) struct ProviderStall {
    label: &'static str,
    silent_secs: u64,
}

/// The stall as a stream error: an I/O timeout, which both retry layers
/// treat as a retryable timeout before any output.
pub(crate) fn stall_error(label: &'static str, silent: Duration) -> StreamError {
    StreamError::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        ProviderStall {
            label,
            silent_secs: silent.as_secs(),
        },
    ))
}

/// Tell the operator that `label` has sent nothing for `silent`.
fn silence_notice(label: &str, silent: Duration) {
    crate::runtime::operator_notice::emit(&format!(
        "{label}: no data from the provider for {} s; still waiting",
        silent.as_secs()
    ));
}

/// Run the buffered provider call `call`, telling the operator while it is
/// pending: after the notice silence and at doubling intervals, counted from
/// the call start. Ends nothing.
pub(crate) async fn notice_while<F: Future>(label: &str, call: F) -> F::Output {
    let Some(first) = current_policy().notice else {
        return call.await;
    };
    tokio::pin!(call);
    let started = Instant::now();
    let mut next = first;
    loop {
        let Some(deadline) = started.checked_add(next) else {
            return call.await;
        };
        tokio::select! {
            biased;
            output = &mut call => return output,
            () = tokio::time::sleep_until(deadline) => {
                silence_notice(label, next);
                next = next.saturating_mul(2);
            }
        }
    }
}

/// The body bytes of `response`, watched for a stall and long silence.
/// Reqwest errors pass through [`StreamError::from`], which strips the URL.
pub(crate) fn watch(
    response: reqwest::Response,
    label: &'static str,
    framing: Framing,
) -> BoxStream<'static, StreamResult<Bytes>> {
    let policy = current_policy();
    let state = Watch {
        inner: response.bytes_stream().boxed(),
        label,
        framing,
        policy,
        keepalives: 0,
        longest_gap: Duration::ZERO,
        last_byte: Instant::now(),
        next_notice: policy.notice,
        line_head: Vec::with_capacity(LINE_HEAD_CAP),
        line_overflow: false,
        ended: false,
    };
    stream::unfold(state, Watch::next_item).boxed()
}

/// What woke the watch.
enum Wake {
    Item(Option<reqwest::Result<Bytes>>),
    Timer,
}

/// Per-response state of [`watch`].
struct Watch {
    inner: BoxStream<'static, reqwest::Result<Bytes>>,
    label: &'static str,
    framing: Framing,
    policy: LivenessPolicy,
    keepalives: u32,
    longest_gap: Duration,
    last_byte: Instant,
    /// Silence at which the next notice is shown; doubles after each one
    /// and resets with every byte.
    next_notice: Option<Duration>,
    /// The first bytes of the current line, carried across chunks.
    line_head: Vec<u8>,
    /// The current line is longer than [`LINE_HEAD_CAP`].
    line_overflow: bool,
    ended: bool,
}

impl Watch {
    /// The silence an armed response may keep; `None` while not armed.
    fn stall_limit(&self) -> Option<Duration> {
        let stall = self.policy.stall?;
        (self.keepalives >= ARMING_KEEPALIVES).then(|| stall.max(self.longest_gap.saturating_mul(LONGEST_GAP_FACTOR)))
    }

    /// The next instant a timer must fire, if any.
    fn next_deadline(&self) -> Option<Instant> {
        let silence = [self.stall_limit(), self.next_notice].into_iter().flatten().min()?;
        self.last_byte.checked_add(silence)
    }

    async fn next_item(mut self) -> Option<(StreamResult<Bytes>, Self)> {
        if self.ended {
            return None;
        }
        loop {
            let wake = match self.next_deadline() {
                Some(deadline) => tokio::select! {
                    biased;
                    item = self.inner.next() => Wake::Item(item),
                    () = tokio::time::sleep_until(deadline) => Wake::Timer,
                },
                None => Wake::Item(self.inner.next().await),
            };
            match wake {
                Wake::Item(Some(Ok(bytes))) => {
                    self.on_bytes(&bytes);
                    return Some((Ok(bytes), self));
                }
                Wake::Item(Some(Err(error))) => {
                    self.ended = true;
                    return Some((Err(StreamError::from(error)), self));
                }
                Wake::Item(None) => {
                    tracing::debug!(
                        decoder = self.label,
                        keepalives = self.keepalives,
                        longest_gap_ms = u64::try_from(self.longest_gap.as_millis()).unwrap_or(u64::MAX),
                        "provider stream ended"
                    );
                    return None;
                }
                Wake::Timer => {
                    let silent = self.last_byte.elapsed();
                    if let Some(limit) = self.stall_limit()
                        && silent >= limit
                    {
                        tracing::warn!(
                            decoder = self.label,
                            keepalives = self.keepalives,
                            silent_secs = silent.as_secs(),
                            "provider stream stalled after keep-alives; ending this round"
                        );
                        self.ended = true;
                        return Some((Err(stall_error(self.label, silent)), self));
                    }
                    if let Some(notice) = self.next_notice
                        && silent >= notice
                    {
                        silence_notice(self.label, notice);
                        self.next_notice = Some(notice.saturating_mul(2));
                    }
                }
            }
        }
    }

    /// Account for one received chunk: the pause before it, the notice
    /// schedule and, for SSE, the keep-alive lines it completes.
    fn on_bytes(&mut self, bytes: &[u8]) {
        let now = Instant::now();
        self.longest_gap = self.longest_gap.max(now.saturating_duration_since(self.last_byte));
        self.last_byte = now;
        self.next_notice = self.policy.notice;
        if self.framing == Framing::Opaque {
            return;
        }
        let before = self.keepalives;
        let mut segments = bytes.split(|byte| *byte == b'\n').peekable();
        while let Some(segment) = segments.next() {
            let room = LINE_HEAD_CAP.saturating_sub(self.line_head.len());
            self.line_head.extend(segment.iter().take(room));
            self.line_overflow |= segment.len() > room;
            if segments.peek().is_some() {
                self.end_line();
            }
        }
        if before < ARMING_KEEPALIVES && self.keepalives >= ARMING_KEEPALIVES {
            tracing::debug!(
                decoder = self.label,
                "provider stream sends keep-alives; stall watch armed"
            );
        }
    }

    /// A line ended: count it when it is a keep-alive.
    fn end_line(&mut self) {
        let line = self.line_head.trim_ascii_end();
        let comment = line.first() == Some(&b':');
        let ping = !self.line_overflow && line == PING_EVENT_LINE;
        if comment || ping {
            self.keepalives = self.keepalives.saturating_add(1);
        }
        self.line_head.clear();
        self.line_overflow = false;
    }
}
