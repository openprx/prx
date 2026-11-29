//! What a provider retry or fallback tells the surface that shows it: the
//! attempt, the class of the failure, the wait and the next candidate. It
//! never carries a response body, a URL, headers or key material.

use super::traits::StreamError;

/// The class of the failure a retry answers, judged from the typed error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderRetryClass {
    /// HTTP 429 or an upstream rate limit.
    RateLimit,
    /// The request timed out.
    Timeout,
    /// HTTP 5xx or an overloaded upstream.
    ServerError,
    /// The connection could not be made or broke.
    Connection,
    /// Another transport failure.
    Network,
    /// A failure the typed error does not classify.
    Other,
}

impl ProviderRetryClass {
    /// The class of a streaming failure by its variant. An HTTP transport
    /// failure is classified where the stream patterns are allowed (the
    /// stream loop and the reliable classifier); here it is a network error.
    pub(crate) fn of_stream_error(error: &StreamError) -> Self {
        if let StreamError::Io(io_error) = error {
            // A provider stall (`liveness::stall_error`) is an I/O timeout.
            if io_error.kind() == std::io::ErrorKind::TimedOut {
                Self::Timeout
            } else {
                Self::Connection
            }
        } else if matches!(error, StreamError::RateLimited { .. }) {
            Self::RateLimit
        } else if matches!(
            error,
            StreamError::Json(_) | StreamError::InvalidSse(_) | StreamError::Provider(_)
        ) {
            Self::Other
        } else {
            Self::Network
        }
    }

    /// The class of the first typed cause in `error`'s chain.
    pub(crate) fn of_error(error: &anyhow::Error) -> Self {
        for cause in error.chain() {
            if let Some(stream) = cause.downcast_ref::<StreamError>() {
                return Self::of_stream_error(stream);
            }
            if let Some(http) = cause.downcast_ref::<reqwest::Error>() {
                return Self::of_http(http);
            }
            if cause.is::<std::io::Error>() {
                return Self::Connection;
            }
        }
        Self::Other
    }

    fn of_http(error: &reqwest::Error) -> Self {
        let status = error.status();
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connection
        } else if status.is_some_and(|status| status == reqwest::StatusCode::TOO_MANY_REQUESTS) {
            Self::RateLimit
        } else if status.is_some_and(|status| status.is_server_error()) {
            Self::ServerError
        } else {
            Self::Network
        }
    }

    /// The words a person reads for this class.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::RateLimit => "rate limit",
            Self::Timeout => "timeout",
            Self::ServerError => "server error",
            Self::Connection => "connection",
            Self::Network => "network error",
            Self::Other => "other error",
        }
    }
}

/// Why the provider layer waits before its next request. A wait class is
/// waited out, never a reason to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderWaitClass {
    /// HTTP 429: the provider's rate limit.
    RateLimit,
    /// HTTP 502, 503, 504 or 529, or an overloaded error body.
    Overload,
    /// The provider's circuit is open; the wait ends at its next probe.
    CircuitOpen,
    /// A cool-down another request learned for this provider.
    SharedCooldown,
}

impl ProviderWaitClass {
    /// The stable machine name of the class, as surfaces send it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::Overload => "overload",
            Self::CircuitOpen => "circuit_open",
            Self::SharedCooldown => "shared_cooldown",
        }
    }

    /// The words a person reads for this class.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::RateLimit => "provider rate limit",
            Self::Overload => "provider overloaded",
            Self::CircuitOpen => "provider circuit open",
            Self::SharedCooldown => "provider cool-down",
        }
    }

    /// The retry class a surface that knows only retry classes shows.
    pub(crate) const fn retry_class(self) -> ProviderRetryClass {
        match self {
            Self::RateLimit | Self::SharedCooldown => ProviderRetryClass::RateLimit,
            Self::Overload | Self::CircuitOpen => ProviderRetryClass::ServerError,
        }
    }
}

/// One retry or fallback decided inside the resilient provider layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderRetryNotice {
    /// The same candidate is tried again after `wait_ms`; `attempt` counts
    /// the retries of this kind from 1.
    Retry {
        attempt: u32,
        class: ProviderRetryClass,
        wait_ms: u64,
    },
    /// The chain moves on to the next candidate, named by `next`
    /// ([`candidate_label`]).
    Fallback { next: String },
}

/// `provider/model` for a person to read. A provider name that holds an
/// endpoint URL is shown by its scheme-free prefix only, so no URL is shown.
pub(crate) fn candidate_label(provider_name: &str, model: &str) -> String {
    let provider = if provider_name.contains("://") {
        provider_name.split(':').next().unwrap_or_default()
    } else {
        provider_name
    };
    format!("{}/{model}", crate::security::redaction::redact_provider_text(provider))
}
