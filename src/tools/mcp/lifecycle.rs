//! Lifecycle of one MCP client connection: which protocol era it speaks and
//! how it is started.
//!
//! PRX prefers protocol 2026-07-28 (`server/discover`, no `initialize`) and
//! falls back to 2025-11-25 (the legacy `initialize` handshake) for servers
//! that only speak the older revision. The era a server answered with is kept
//! by the caller so later connections to that server skip the probe.

use super::McpClient;
use super::usage::{self, SessionCell};
use super::usage_transport::ObservedTransport;
use anyhow::Context;
use rmcp::RoleClient;
use rmcp::model::{
    ClientConfig, ElicitationCapability, ExtensionCapabilities, FormElicitationCapability, Implementation, JsonObject,
    ProtocolVersion, TASKS_EXTENSION_ID, UrlElicitationCapability,
};
use rmcp::service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt};
use rmcp::transport::IntoTransport;
use std::time::{Duration, Instant};

/// Time the automatic probe may take on top of the startup timeout. rmcp
/// waits up to this long for `server/discover` before it falls back to the
/// legacy handshake, so a legacy server that never answers the probe still
/// starts within the budget.
const AUTO_PROBE_ALLOWANCE: Duration = Duration::from_secs(10);

/// The protocol era a server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum McpEra {
    Modern,
    Legacy,
}

/// The era to try on a second attempt after a first attempt with `first` failed
/// with `error`, or `None` when the failure is final.
///
/// - A kept era (`first` is `Some`) is retried once with a fresh probe (`None`),
///   for any error.
/// - First contact (`first` is `None`) retries with the legacy handshake
///   (2025-11-25) only on three typed handshake errors: `ExpectedInitResult`
///   (a `server/discover` reply that is not a valid `DiscoverResult`),
///   `UncorrelatedErrorResponse` and `ConflictInitResponseId` (a stale reply
///   to the probe, seen when a slow legacy server answers after `initialize`
///   has been sent on the same pipe).
///
/// Transport, timeout and authentication failures are never retried here.
#[expect(
    clippy::option_option,
    reason = "outer `None` means the failure is final, `Some(None)` means retry without a kept era; callers match both layers"
)]
pub(super) fn retry_era(first: Option<McpEra>, error: &anyhow::Error) -> Option<Option<McpEra>> {
    match first {
        Some(_) => Some(None),
        None if matches!(
            error.downcast_ref::<ClientInitializeError>(),
            Some(
                ClientInitializeError::ExpectedInitResult(_)
                    | ClientInitializeError::UncorrelatedErrorResponse { .. }
                    | ClientInitializeError::ConflictInitResponseId(..)
            )
        ) =>
        {
            Some(Some(McpEra::Legacy))
        }
        None => None,
    }
}

/// The era for the next attempt after attempt `attempt` (0 is the first)
/// failed with `error` while trying `era`, or `None` when the failure is final.
///
/// A start makes at most three attempts: a kept era, then a fresh probe
/// ([`retry_era`]), then, when that probe failed with one of the typed
/// handshake errors, the legacy handshake ([`retry_era`] consulted once more
/// for the probe). A server that changed to the legacy revision since its era
/// was kept therefore still connects. Any other failure of a second attempt is
/// final, so the chain never loops.
#[expect(
    clippy::option_option,
    reason = "same contract as `retry_era`: outer `None` is final, `Some(None)` retries without a kept era"
)]
pub(super) fn next_attempt_era(attempt: u8, era: Option<McpEra>, error: &anyhow::Error) -> Option<Option<McpEra>> {
    match (attempt, era) {
        (0, _) | (1, None) => retry_era(era, error),
        _ => None,
    }
}

/// Log a further attempt. Only the server name is logged, never the reply or URL.
pub(super) fn note_retry(server_name: &str, next: Option<McpEra>) {
    match next {
        Some(McpEra::Legacy) => tracing::info!(
            server = server_name,
            "MCP server did not answer server/discover with a modern result; using the legacy handshake"
        ),
        _ => tracing::warn!(server = server_name, "MCP cached protocol era failed; probing again"),
    }
}

/// The client identity and capabilities PRX presents to every MCP server.
///
/// PRX declares elicitation in both modes, form and URL: a server that
/// answers a request with `input_required` gets its questions handed to the
/// model, which answers them with `mcp_call action=respond`. Sampling and
/// roots (both deprecated) are not declared.
///
/// PRX also opts in to the tasks extension (`io.modelcontextprotocol/tasks`,
/// no settings): a server may then answer `tools/call` with a task, which PRX
/// polls to its end (`tasks.rs`).
pub(super) fn client_config() -> ClientConfig {
    let mut info = ClientConfig::default();
    info.client_info = Implementation::new("openprx", env!("CARGO_PKG_VERSION"));
    info.capabilities.elicitation = Some(
        ElicitationCapability::new()
            .with_form(FormElicitationCapability::new())
            .with_url(UrlElicitationCapability::new()),
    );
    info.capabilities.extensions = Some(ExtensionCapabilities::from([(
        TASKS_EXTENSION_ID.to_owned(),
        JsonObject::new(),
    )]));
    info
}

/// Start a client of `server_name` over `transport`.
///
/// The transport is wrapped in an [`ObservedTransport`], so every request of
/// the connection (start, discovery, calls, listens, task polls) is recorded
/// and logged under target `mcp_usage`; a started connection logs
/// `mcp.connect`. `session` is the HTTP session cell of a streamable-HTTP
/// connection and `None` for stdio.
///
/// `era` is the era learnt for this server earlier, or `None` when unknown:
/// - `None` probes with `server/discover` and falls back to `initialize`
///   (requesting 2025-11-25) when the server is legacy;
/// - `Some(Modern)` sends `server/discover` only;
/// - `Some(Legacy)` sends `initialize` only.
///
/// Returns the running client and the era the server answered with.
pub(super) async fn start<T, E, A>(
    server_name: &str,
    transport: T,
    session: Option<SessionCell>,
    era: Option<McpEra>,
    startup_timeout: Duration,
) -> anyhow::Result<(McpClient, McpEra)>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let preferred_versions = vec![ProtocolVersion::V_2026_07_28];
    let (lifecycle, budget) = match era {
        None => (
            ClientLifecycleMode::Auto {
                preferred_versions,
                legacy_version: Some(ProtocolVersion::V_2025_11_25),
            },
            startup_timeout.saturating_add(AUTO_PROBE_ALLOWANCE),
        ),
        Some(McpEra::Modern) => (ClientLifecycleMode::Discover { preferred_versions }, startup_timeout),
        Some(McpEra::Legacy) => (ClientLifecycleMode::Initialize, startup_timeout),
    };

    // The legacy `initialize` request carries the protocol version of the
    // client's own info, so a legacy start names 2025-11-25 there.
    let mut info = client_config();
    if era == Some(McpEra::Legacy) {
        info.protocol_version = ProtocolVersion::V_2025_11_25;
    }

    let kind = if session.is_some() { "http" } else { "stdio" };
    let observed = ObservedTransport::new(transport.into_transport(), server_name, session);
    let connection = observed.connection();
    let started = Instant::now();
    let client = tokio::time::timeout(budget, info.serve_with_lifecycle(observed, lifecycle))
        .await
        .map_err(|_| anyhow::anyhow!("MCP startup timed out after {} ms", budget.as_millis()))??;

    let server_info = client
        .peer()
        .peer_info()
        .context("MCP server completed startup without reporting its protocol version")?;
    let learnt = if server_info.protocol_version.has_initialize() {
        McpEra::Legacy
    } else {
        McpEra::Modern
    };
    let era_label = match learnt {
        McpEra::Modern => "modern",
        McpEra::Legacy => "legacy",
    };
    usage::connected(
        connection,
        kind,
        &server_info.protocol_version.to_string(),
        era_label,
        started.elapsed(),
    );
    Ok((client, learnt))
}
