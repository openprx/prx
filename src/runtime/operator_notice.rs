//! Operator notices: short status lines for the person running PRX.
//!
//! A notice is never part of the reply and never reaches the model's context.
//! Where it appears depends on the surface of the process: the interactive TUI
//! registers a sink that shows it as a system line; every other surface
//! (`--plain`, `prx chat --message`, daemons) writes it to stderr, so a
//! one-shot's stdout stays exactly the reply.
use crate::providers::retry_notice::ProviderRetryNotice;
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
