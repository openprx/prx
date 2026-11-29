//! Operator notices: short status lines for the person running PRX.
//!
//! A notice is never part of the reply and never reaches the model's context.
//! Where it appears depends on the surface of the process: the interactive TUI
//! registers a sink that shows it as a system line; every other surface
//! (`--plain`, `prx chat --message`, daemons) writes it to stderr, so a
//! one-shot's stdout stays exactly the reply.
//!
//! A provider wait goes to the turn's own sink when the surface running the
//! turn installed one ([`with_turn_wait_sink`]): the gateway, a bridge or the
//! TUI then show it with its end time. Without one it goes the way every
//! other notice goes.
use crate::providers::retry_notice::{ProviderRetryNotice, ProviderWait};
use std::io::Write as _;
use std::sync::Arc;

type Sink = Arc<dyn Fn(&str) + Send + Sync>;

type RetrySink = Arc<dyn Fn(ProviderRetryNotice) + Send + Sync>;

static SINK: parking_lot::Mutex<Option<Sink>> = parking_lot::Mutex::new(None);

static RETRY_SINK: parking_lot::Mutex<Option<RetrySink>> = parking_lot::Mutex::new(None);

/// Show `text` to the operator: in the registered TUI sink, else on stderr.
pub(crate) fn emit(text: &str) {
    let sink = SINK.lock().clone();
    match sink {
        Some(sink) => sink(text),
        None => {
            let mut stderr = std::io::stderr().lock();
            if writeln!(stderr, "{text}").and_then(|()| stderr.flush()).is_err() {
                tracing::debug!("operator notice could not be written to stderr");
            }
        }
    }
}

/// Show a provider retry or fallback: to the registered retry sink (the
/// TUI), else as `fallback_text` through [`emit`] when there is one. Without
/// a retry sink a notice with no fallback text is shown nowhere, so every
/// other surface prints exactly what it printed before retries were typed.
pub(crate) fn emit_provider_retry(notice: ProviderRetryNotice, fallback_text: Option<&str>) {
    let sink = RETRY_SINK.lock().clone();
    match (sink, fallback_text) {
        (Some(sink), _) => sink(notice),
        (None, Some(text)) => emit(text),
        (None, None) => {}
    }
}

/// The sink a surface installs around one turn for that turn's provider
/// waits. It is called on the task that waits, holds no lock of this module
/// and must not block.
pub(crate) type ProviderWaitSink = Arc<dyn Fn(&ProviderWait) + Send + Sync>;

tokio::task_local! {
    static TURN_WAIT_SINK: Option<ProviderWaitSink>;
}

/// Run `future` with `sink` as its turn's provider wait sink. A surface
/// wraps its turn in this; the streaming driver wraps its spawned task with
/// the sink of the turn that created the stream, so the sink follows it.
pub(crate) async fn with_turn_wait_sink<F: Future>(sink: Option<ProviderWaitSink>, future: F) -> F::Output {
    TURN_WAIT_SINK.scope(sink, future).await
}

/// The provider wait sink of the running turn, if its surface installed one.
pub(crate) fn turn_wait_sink() -> Option<ProviderWaitSink> {
    TURN_WAIT_SINK.try_with(Clone::clone).ok().flatten()
}

/// Show a provider wait when it starts: to the turn's sink when its surface
/// installed one, else to the TUI retry sink as `retry` when there is one,
/// else as the wait's line through [`emit`] (the TUI's system line, or
/// stderr).
pub(crate) fn emit_provider_wait(wait: &ProviderWait, retry: Option<ProviderRetryNotice>) {
    if let Some(sink) = turn_wait_sink() {
        sink(wait);
        return;
    }
    let retry_sink = RETRY_SINK.lock().clone();
    match (retry_sink, retry) {
        (Some(sink), Some(notice)) => sink(notice),
        _ => emit(&wait.text()),
    }
}

/// Show that a long provider wait goes on, `left_ms` still to wait. Only a
/// surface without a turn sink and without the TUI gets this line (stderr):
/// those two show their own countdown from the wait's end time.
pub(crate) fn emit_provider_wait_progress(wait: &ProviderWait, left_ms: u64) {
    if turn_wait_sink().is_some() || RETRY_SINK.lock().is_some() {
        return;
    }
    emit(&wait.progress_text(left_ms));
}

/// Keeps the TUI sinks registered; dropping it restores stderr.
pub(crate) struct SinkRegistration(());

impl Drop for SinkRegistration {
    fn drop(&mut self) {
        *SINK.lock() = None;
        *RETRY_SINK.lock() = None;
    }
}

/// Route notices to `sink` (the TUI's system lines) and provider retries to
/// `retry_sink` while the returned registration lives.
pub(crate) fn register_sinks(
    sink: impl Fn(&str) + Send + Sync + 'static,
    retry_sink: impl Fn(ProviderRetryNotice) + Send + Sync + 'static,
) -> SinkRegistration {
    *SINK.lock() = Some(Arc::new(sink));
    *RETRY_SINK.lock() = Some(Arc::new(retry_sink));
    SinkRegistration(())
}
