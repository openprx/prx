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
//! Keep-alives are not content. An SSE response that has delivered no content
//! line (anything but a blank line, a comment or an `event: ping` event) for
//! `provider_stall_secs` since its headers is ended as a stall although its
//! keep-alives still arrive (OpenRouter sends `: OPENROUTER PROCESSING` while
//! a model is queued, for as long as the upstream lets it). A response that
//! has delivered content keeps the silence rule above.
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

/// A buffered (non-streaming) call may stay pending for this many times
/// `provider_stall_secs`, counted from its start, before it is ended. A
/// buffered call sends nothing until the whole answer exists, and a slow
/// model may legitimately need longer than a streaming silence; ending such
/// a call makes every retry fail the same way, so this factor is never set
/// below the slowest answer time measured for the configured models.
const BUFFERED_SILENCE_FACTOR: u32 = 1;

/// The label a buffered call's no-data error carries; the failure log names
/// the provider and model beside it.
const BUFFERED_CALL_LABEL: &str = "buffered provider call";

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

    /// How long a buffered call may stay pending; `None` when the stall
    /// watch is off.
    fn buffered_limit(&self) -> Option<Duration> {
        self.stall.map(|stall| stall.saturating_mul(BUFFERED_SILENCE_FACTOR))
    }
}

static POLICY: parking_lot::RwLock<LivenessPolicy> = parking_lot::RwLock::new(LivenessPolicy::DEFAULT);

/// The policy in force.
pub(crate) fn current_policy() -> LivenessPolicy {
    *POLICY.read()
}

/// The longest wait a provider may impose before a retry (`Retry-After` or
/// the wait schedule): `provider_stall_secs`, so no wait outlasts the silence
/// a call itself may keep. `None` when the stall watch is off.
pub(crate) fn wait_cap() -> Option<Duration> {
    current_policy().stall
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

/// Which silence ended a provider call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StallKind {
    /// An armed response fell silent after its keep-alives.
    AfterKeepalives,
    /// No byte came within the no-data limit: no response, no headers, or an
    /// un-armed body that stopped.
    NoData,
    /// Only keep-alives came within the no-data limit: no content line.
    KeepalivesOnly,
}

/// A provider call ended for silence. It names the provider label and the
/// silence only.
#[derive(Debug)]
pub(crate) struct ProviderStall {
    label: &'static str,
    silent_secs: u64,
    kind: StallKind,
}

impl std::fmt::Display for ProviderStall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            StallKind::AfterKeepalives => write!(
                f,
                "{}: provider stream stalled, no data for {} s after keep-alives",
                self.label, self.silent_secs
            ),
            StallKind::NoData => write!(f, "{}: no data for {} s, call ended", self.label, self.silent_secs),
            StallKind::KeepalivesOnly => write!(
                f,
                "{}: only keep-alives and no content for {} s, call ended",
                self.label, self.silent_secs
            ),
        }
    }
}

impl std::error::Error for ProviderStall {}

/// A silence of `kind` as a stream error: an I/O timeout, which both retry
/// layers treat as a retryable timeout before any output.
fn silence_error(label: &'static str, silent: Duration, kind: StallKind) -> StreamError {
    StreamError::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        ProviderStall {
            label,
            silent_secs: silent.as_secs(),
            kind,
        },
    ))
}

/// The stall of an armed response as a stream error.
pub(crate) fn stall_error(label: &'static str, silent: Duration) -> StreamError {
    silence_error(label, silent, StallKind::AfterKeepalives)
}

/// Whether `error` is a call PRX ended for silence ([`ProviderStall`]). The
/// buffered classifiers read error text for HTTP statuses; a silence such as
/// "420 s" must not read as one, so they ask this first.
pub(crate) fn is_provider_stall(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<StreamError>().is_some_and(|stream| {
            matches!(stream, StreamError::Io(io) if io.get_ref().is_some_and(|inner| inner.is::<ProviderStall>()))
        }) || cause.is::<ProviderStall>()
    })
}

/// Tell the operator that `label` has sent nothing for `silent`.
fn silence_notice(label: &str, silent: Duration) {
    crate::runtime::operator_notice::emit(&format!(
        "{label}: no data from the provider for {} s; still waiting",
        silent.as_secs()
    ));
}

/// Tell the operator that the call to `label` was ended after `silent`.
fn cut_notice(label: &str, silent: Duration) {
    tracing::warn!(
        provider = %crate::security::redaction::redact_provider_text(label),
        silent_secs = silent.as_secs(),
        "provider sent no data within the limit; ending this call for retry or fallback"
    );
    crate::runtime::operator_notice::emit(&format!(
        "{label}: no data from the provider for {} s; call ended, retrying",
        silent.as_secs()
    ));
}

/// Tell the operator that the call to `label` was ended after `silent` of
/// keep-alives without content.
fn keepalive_cut_notice(label: &str, silent: Duration) {
    tracing::warn!(
        provider = %crate::security::redaction::redact_provider_text(label),
        silent_secs = silent.as_secs(),
        "provider sent only keep-alives and no content within the limit; ending this call for retry or fallback"
    );
    crate::runtime::operator_notice::emit(&format!(
        "{label}: only keep-alives and no content from the provider for {} s; call ended, retrying",
        silent.as_secs()
    ));
}

/// Whether a buffered call to the chain member `id` is ended when it stays
/// silent. Ollama is exempt: loading a local model sends nothing for
/// minutes, and that silence is normal.
pub(crate) fn buffered_cut_applies(id: &super::ProviderId) -> bool {
    id.catalog_name() != Some("ollama")
}

/// Run the buffered provider call `call`, telling the operator while it is
/// pending: after the notice silence and at doubling intervals, counted from
/// the call start. When `cut` holds and the call is still pending at
/// `provider_stall_secs` x [`BUFFERED_SILENCE_FACTOR`], it is dropped and
/// answered with the same retryable timeout an armed stall gets. Only the
/// call itself is measured: retry and rate-limit waits happen outside it.
pub(crate) fn watch_buffered<'a, T, F>(
    label: String,
    cut: bool,
    call: F,
) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>
where
    T: Send + 'a,
    F: Future<Output = anyhow::Result<T>> + Send + 'a,
{
    Box::pin(async move {
        let policy = current_policy();
        let limit = if cut { policy.buffered_limit() } else { None };
        tokio::pin!(call);
        let started = Instant::now();
        let mut next_notice = policy.notice;
        loop {
            let notice_at = next_notice.and_then(|silence| started.checked_add(silence));
            let cut_at = limit.and_then(|silence| started.checked_add(silence));
            let Some(deadline) = [notice_at, cut_at].into_iter().flatten().min() else {
                return call.await;
            };
            tokio::select! {
                biased;
                output = &mut call => return output,
                () = tokio::time::sleep_until(deadline) => {
                    if let Some(limit) = limit
                        && cut_at.is_some_and(|at| at <= deadline)
                    {
                        cut_notice(&label, limit);
                        return Err(silence_error(BUFFERED_CALL_LABEL, limit, StallKind::NoData).into());
                    }
                    if let Some(notice) = next_notice {
                        silence_notice(&label, notice);
                        next_notice = Some(notice.saturating_mul(2));
                    }
                }
            }
        }
    })
}

/// The start of one streaming provider call. Its wait for the response
/// headers, over every request the call sends, may last
/// `provider_stall_secs` from this start.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CallStart {
    started: Instant,
    limit: Option<Duration>,
}

impl CallStart {
    /// A call that starts now, under the policy in force.
    pub(crate) fn now() -> Self {
        Self {
            started: Instant::now(),
            limit: current_policy().stall,
        }
    }

    /// Await `send`, a request up to its response headers. When the limit
    /// from the call start passes first, the request is dropped and the
    /// call answers with the retryable no-data timeout.
    pub(crate) fn headers<'a, T, F>(
        self,
        label: &'static str,
        send: F,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<T, StreamError>> + Send + 'a>>
    where
        T: Send + 'a,
        F: Future<Output = T> + Send + 'a,
    {
        Box::pin(async move {
            let Some(limit) = self.limit else {
                return Ok(send.await);
            };
            let Some(deadline) = self.started.checked_add(limit) else {
                return Ok(send.await);
            };
            tokio::time::timeout_at(deadline, send).await.map_or_else(
                |_elapsed| {
                    cut_notice(label, limit);
                    Err(silence_error(label, limit, StallKind::NoData))
                },
                Ok,
            )
        })
    }
}

impl CallStart {
    /// Send `request` and await its response headers within the limit
    /// ([`headers`](Self::headers)). Reqwest errors pass through
    /// [`StreamError::from`], which strips the URL.
    pub(crate) fn send(
        self,
        label: &'static str,
        request: reqwest::RequestBuilder,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<reqwest::Response, StreamError>> + Send>> {
        Box::pin(async move {
            self.headers(label, request.send())
                .await
                .and_then(|sent| sent.map_err(StreamError::from))
        })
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
    let started = Instant::now();
    let state = Watch {
        inner: response.bytes_stream().boxed(),
        label,
        framing,
        policy,
        keepalives: 0,
        longest_gap: Duration::ZERO,
        started,
        last_byte: started,
        next_notice: policy.notice,
        line_head: Vec::with_capacity(LINE_HEAD_CAP),
        line_overflow: false,
        in_ping_event: false,
        content_seen: false,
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
    /// When the body started (the response headers arrived).
    started: Instant,
    last_byte: Instant,
    /// Silence at which the next notice is shown; doubles after each one
    /// and resets with every byte.
    next_notice: Option<Duration>,
    /// The first bytes of the current line, carried across chunks.
    line_head: Vec<u8>,
    /// The current line is longer than [`LINE_HEAD_CAP`].
    line_overflow: bool,
    /// The current SSE event is an `event: ping`, so its data line is a
    /// keep-alive too.
    in_ping_event: bool,
    /// An SSE content line has arrived; until then only keep-alives came.
    content_seen: bool,
    ended: bool,
}

impl Watch {
    /// Whether the response has shown a keep-alive cadence.
    const fn armed(&self) -> bool {
        self.keepalives >= ARMING_KEEPALIVES
    }

    /// The silence the response may keep: an armed one by its pauses, an
    /// un-armed SSE one `provider_stall_secs`; `None` for an opaque body or
    /// with the stall watch off.
    fn stall_limit(&self) -> Option<Duration> {
        let stall = self.policy.stall?;
        if self.armed() {
            Some(stall.max(self.longest_gap.saturating_mul(LONGEST_GAP_FACTOR)))
        } else {
            (self.framing == Framing::Sse).then_some(stall)
        }
    }

    /// The instant an SSE response that has delivered no content is ended,
    /// whatever keep-alives it sends; `None` once content came, for an
    /// opaque body or with the stall watch off.
    fn content_deadline(&self) -> Option<Instant> {
        if self.content_seen || self.framing != Framing::Sse {
            return None;
        }
        self.started.checked_add(self.policy.stall?)
    }

    /// The next instant a timer must fire, if any.
    fn next_deadline(&self) -> Option<Instant> {
        let silence = [self.stall_limit(), self.next_notice]
            .into_iter()
            .flatten()
            .min()
            .and_then(|silence| self.last_byte.checked_add(silence));
        [silence, self.content_deadline()].into_iter().flatten().min()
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
                    if let Some(limit) = self.policy.stall
                        && self.content_deadline().is_some_and(|at| at <= Instant::now())
                    {
                        self.ended = true;
                        keepalive_cut_notice(self.label, limit);
                        return Some((Err(silence_error(self.label, limit, StallKind::KeepalivesOnly)), self));
                    }
                    let silent = self.last_byte.elapsed();
                    if let Some(limit) = self.stall_limit()
                        && silent >= limit
                    {
                        self.ended = true;
                        if !self.armed() {
                            cut_notice(self.label, silent);
                            return Some((Err(silence_error(self.label, silent, StallKind::NoData)), self));
                        }
                        tracing::warn!(
                            decoder = self.label,
                            keepalives = self.keepalives,
                            silent_secs = silent.as_secs(),
                            "provider stream stalled after keep-alives; ending this round"
                        );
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

    /// A line ended: count it when it is a keep-alive, and note content when
    /// it is neither a keep-alive nor an event separator.
    fn end_line(&mut self) {
        let line = self.line_head.trim_ascii_end();
        let blank = line.is_empty() && !self.line_overflow;
        let comment = line.first() == Some(&b':');
        let ping = !self.line_overflow && line == PING_EVENT_LINE;
        if comment || ping {
            self.keepalives = self.keepalives.saturating_add(1);
        }
        if blank {
            self.in_ping_event = false;
        } else if ping {
            self.in_ping_event = true;
        } else if !comment && !self.in_ping_event {
            self.content_seen = true;
        }
        self.line_head.clear();
        self.line_overflow = false;
    }
}
