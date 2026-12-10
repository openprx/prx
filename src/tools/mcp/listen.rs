//! List freshness: the list listener of each live connection, and the
//! per-server relisting that its notifications and `ttlMs` hints trigger.
//!
//! A connection to a 2026-07-28 server gets one `subscriptions/listen` stream
//! that asks for `toolsListChanged` when the server declares
//! `tools.listChanged` and for `resourcesListChanged` when it declares
//! `resources.listChanged`. A notification only marks the server stale for
//! that list; the next catalog refresh lists it again, over its live
//! connection when there is one (tools also through discovery otherwise). A
//! server without `tools.listChanged` has its tools listed again once its
//! `ttlMs` has passed.
//!
//! A changed tool list is committed under the state lock with the server's
//! freshness generation, not the global epoch, so only the aliases of that
//! server are invalidated. An unchanged list commits nothing. A resource
//! relist records the server's resource count (`mcp_call status`); reads stay
//! live and are never served from it.

use super::client::discovered_tool_meta;
use super::lifecycle::McpEra;
use super::{DiscoveredToolMeta, McpClient, McpTool};
use crate::security::redaction::redact_provider_text;
use crate::tools::traits::Tool;
use rmcp::RoleClient;
use rmcp::model::{ServerNotification, SubscriptionFilter};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// The shortest rediscovery interval a `ttlMs` hint can ask for.
const MIN_TTL: Duration = Duration::from_secs(60);

/// The first wait after the stream ends, doubled after each short-lived or failed attempt.
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A stream that lived this long counts as healthy.
const STABLE_AFTER: Duration = Duration::from_secs(60);

/// Servers a listener marked stale, per list, waiting for the next catalog refresh.
#[derive(Default)]
pub(super) struct StaleMarks {
    /// Servers whose tool list changed.
    tools: HashSet<String>,
    /// Servers whose resource list changed.
    resources: HashSet<String>,
}

impl StaleMarks {
    fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.resources.is_empty()
    }

    /// Drop every mark (a full rediscovery lists every server again).
    pub(super) fn clear(&mut self) {
        self.tools.clear();
        self.resources.clear();
    }
}

/// The stale marks shared by the listeners and the refresh of one tool.
pub(super) type StaleSet = Arc<parking_lot::Mutex<StaleMarks>>;

/// The deadline a `ttlMs` hint sets for the next rediscovery of a server, or
/// `None` when the server gave no hint or the deadline is not representable
/// (no TTL relist; a `list_changed` still works).
pub(super) fn ttl_deadline(ttl_ms: Option<u64>) -> Option<Instant> {
    ttl_ms.and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms).max(MIN_TTL)))
}

/// Start the list listener of one connection. Returns `None` unless the
/// connection speaks the 2026-07-28 era and the server declares
/// `tools.listChanged` or `resources.listChanged`; the stream asks for exactly
/// the declared ones. The subscription ends with the connection or when the
/// server ends it; a later connection opens a new one.
pub(super) fn spawn_list_listener(
    server: &str,
    peer: rmcp::Peer<RoleClient>,
    era: McpEra,
    stale: &StaleSet,
) -> Option<tokio::task::AbortHandle> {
    if era != McpEra::Modern {
        return None;
    }
    let filter = list_filter(&peer)?;
    let stale = Arc::clone(stale);
    let server = server.to_string();
    let task = tokio::spawn(async move {
        let mut subscription = match open_list_subscription(&peer, &filter).await {
            Ok(Some(subscription)) => subscription,
            Ok(None) => {
                // An empty acknowledgment (a token without push) keeps no stream;
                // dropping the subscription cancels it on the wire.
                tracing::debug!(server = %server, "MCP list listener not acknowledged; closed");
                return;
            }
            Err(error) => {
                let error = redact_provider_text(&error);
                tracing::warn!(server = %server, error = %error, "MCP list listener did not start");
                return;
            }
        };
        let mut backoff = BACKOFF_FIRST;
        loop {
            let started = Instant::now();
            while let Ok(Some(notification)) = subscription.next().await {
                match notification {
                    ServerNotification::ToolListChangedNotification(_) => {
                        stale.lock().tools.insert(server.clone());
                    }
                    ServerNotification::ResourceListChangedNotification(_) => {
                        stale.lock().resources.insert(server.clone());
                        tracing::debug!(server = %server, "MCP resource list changed; relisted at the next refresh");
                    }
                    _ => {}
                }
            }
            let acknowledged = subscription.acknowledged().clone();
            drop(subscription);
            tracing::info!(target: "mcp_usage", server = ?super::usage::label(&server), "mcp.listen.closed");
            // A stream that lived long enough was healthy: the next outage starts again at 1 s.
            backoff = if started.elapsed() >= STABLE_AFTER {
                BACKOFF_FIRST
            } else {
                backoff.saturating_mul(2).min(BACKOFF_MAX)
            };
            subscription = loop {
                if peer.is_transport_closed() {
                    return;
                }
                tokio::time::sleep(jittered(backoff)).await;
                if peer.is_transport_closed() {
                    return;
                }
                match open_list_subscription(&peer, &filter).await {
                    Ok(Some(next)) => break next,
                    // The server stopped acknowledging push: nothing to reopen.
                    Ok(None) => return,
                    Err(_) => {
                        tracing::debug!(server = %server, "MCP list listener reopen failed; retrying");
                        backoff = backoff.saturating_mul(2).min(BACKOFF_MAX);
                    }
                }
            };
            // A change may have been missed while the stream was down.
            {
                let mut marks = stale.lock();
                if acknowledged.tools_list_changed == Some(true) {
                    marks.tools.insert(server.clone());
                }
                if acknowledged.resources_list_changed == Some(true) {
                    marks.resources.insert(server.clone());
                }
            }
            tracing::debug!(server = %server, "MCP list listener reopened");
        }
    });
    Some(task.abort_handle())
}

/// The list notifications the server declares, or `None` when it declares neither.
fn list_filter(peer: &rmcp::Peer<RoleClient>) -> Option<SubscriptionFilter> {
    let capabilities = &peer.peer_info()?.capabilities;
    let tools = capabilities.tools.as_ref().and_then(|tools| tools.list_changed) == Some(true);
    let resources = capabilities
        .resources
        .as_ref()
        .and_then(|resources| resources.list_changed)
        == Some(true);
    if !tools && !resources {
        return None;
    }
    let mut builder = SubscriptionFilter::builder();
    if tools {
        builder = builder.tools_list_changed();
    }
    if resources {
        builder = builder.resources_list_changed();
    }
    Some(builder.build())
}

/// Open the list subscription. `Ok(None)` when the server acknowledges no
/// list push; `Err` carries the failure text.
async fn open_list_subscription(
    peer: &rmcp::Peer<RoleClient>,
    filter: &SubscriptionFilter,
) -> Result<Option<rmcp::service::Subscription>, String> {
    let subscription = peer.listen(filter.clone()).await.map_err(|error| error.to_string())?;
    let acknowledged = subscription.acknowledged();
    let any = acknowledged.tools_list_changed == Some(true) || acknowledged.resources_list_changed == Some(true);
    Ok(any.then_some(subscription))
}

/// `base` with +/-20% random jitter, so reopens of many listeners do not align.
fn jittered(base: Duration) -> Duration {
    let factor = 0.4_f64.mul_add(rand::random::<f64>(), 0.8);
    Duration::try_from_secs_f64(base.as_secs_f64() * factor).unwrap_or(base)
}

/// Whether a connection can still carry a call.
pub(super) fn is_live(client: &McpClient) -> bool {
    !client.is_closed() && !client.is_transport_closed()
}

fn tools_map(tools: Vec<rmcp::model::Tool>) -> HashMap<String, DiscoveredToolMeta> {
    tools
        .into_iter()
        .map(|tool| (tool.name.to_string(), discovered_tool_meta(tool)))
        .collect()
}

impl McpTool {
    /// Whether a stale mark or a passed `ttlMs` deadline asks for a pass.
    pub(super) fn freshness_due(&self) -> bool {
        if !self.stale.lock().is_empty() {
            return true;
        }
        let now = Instant::now();
        self.ttl_due.lock().values().any(|due| *due <= now)
    }

    /// Re-list the stale servers and the servers whose `ttlMs` has passed.
    /// The caller holds the lifecycle write lock, so no session is started
    /// or closed by another refresh meanwhile.
    pub(super) async fn refresh_stale_servers(&self) {
        let now = Instant::now();
        let (mut due, resources) = {
            let mut marks = self.stale.lock();
            (std::mem::take(&mut marks.tools), std::mem::take(&mut marks.resources))
        };
        {
            let mut ttl = self.ttl_due.lock();
            let expired: Vec<String> = ttl
                .iter()
                .filter(|(_, deadline)| **deadline <= now)
                .map(|(name, _)| name.clone())
                .collect();
            for name in expired {
                ttl.remove(&name);
                due.insert(name);
            }
        }
        for server in due {
            self.refresh_one_server(&server).await;
        }
        for server in resources {
            self.relist_resources(&server).await;
        }
    }

    /// List the resources of `server` again after a `resources/list_changed`,
    /// over its live connection, and record the count. Without a live
    /// connection nothing is listed: reads are live, so nothing can be stale.
    async fn relist_resources(&self, server: &str) {
        if self.retired.lock().contains(server) {
            return;
        }
        let Some(config) = self.state.read().effective_config.servers.get(server).cloned() else {
            return;
        };
        let Some(peer) = self.live_peer(server).await else {
            return;
        };
        let timeout = Duration::from_millis(config.bounded_request_timeout_ms());
        let _trace = super::usage::scope_paginated_request(server, "resources/list");
        match tokio::time::timeout(timeout, peer.list_all_resources_with_cache_hint()).await {
            Ok(Ok(list)) => {
                let count = list.items.len();
                let mut state = self.state.write();
                if state.effective_config.servers.contains_key(server) {
                    state.resource_counts.insert(server.to_string(), count);
                }
                tracing::debug!(server, resources = count, "MCP resource list relisted");
            }
            Ok(Err(error)) => {
                let error = redact_provider_text(&error.to_string());
                tracing::warn!(server, error = %error, "MCP resource relist failed");
            }
            Err(_) => tracing::warn!(server, "MCP resource relist timed out"),
        }
    }

    async fn refresh_one_server(&self, server: &str) {
        if self.retired.lock().contains(server) {
            return;
        }
        let (observed_epoch, config) = {
            let state = self.state.read();
            (
                state.mcp_state_epoch,
                state.effective_config.servers.get(server).cloned(),
            )
        };
        let Some(config) = config else {
            return;
        };

        let listed = match self.live_peer(server).await {
            Some(peer) => {
                let timeout = Duration::from_millis(config.bounded_request_timeout_ms());
                let _trace = super::usage::scope_paginated_request(server, "tools/list");
                match tokio::time::timeout(timeout, peer.list_all_tools_with_cache_hint()).await {
                    Ok(Ok(list)) => Ok((tools_map(list.items), list.ttl_ms, None)),
                    Ok(Err(error)) => Err(anyhow::Error::from(error)),
                    Err(_) => Err(anyhow::anyhow!(
                        "MCP tool listing timed out after {} ms",
                        config.bounded_request_timeout_ms()
                    )),
                }
            }
            None => Self::discover_server_tools(
                server,
                &config,
                self.launch_root.as_deref(),
                self.full(),
                None,
                &self.http_sessions,
                &self.stale,
            )
            .await
            .map(|(tools, era, ttl_ms)| (tools, ttl_ms, Some(era))),
        };
        match listed {
            Ok((tools, ttl_ms, era)) => self.commit_listing(server, observed_epoch, tools, ttl_ms, era),
            Err(error) => {
                let error = redact_provider_text(&error.to_string());
                tracing::warn!(server, error = %error, "MCP tool freshness refresh failed; the previous list is kept");
                // Back off instead of re-marking: a failing server is retried
                // no sooner than MIN_TTL, while a later list_changed still
                // marks it stale at once.
                let mut ttl = self.ttl_due.lock();
                match Instant::now().checked_add(MIN_TTL) {
                    Some(retry_at) => {
                        ttl.insert(server.to_string(), retry_at);
                    }
                    None => {
                        ttl.remove(server);
                    }
                }
            }
        }
    }

    /// The peer of a live stdio call session or HTTP connection of `server`.
    async fn live_peer(&self, server: &str) -> Option<rmcp::Peer<RoleClient>> {
        let stdio = self.stdio_sessions.lock().get(server).cloned();
        if let Some(slot) = stdio {
            let guard = slot.lock().await;
            if let Some(session) = guard.as_ref().filter(|session| is_live(&session.client)) {
                return Some(session.client.peer().clone());
            }
        }
        let http = self.http_sessions.lock().get(server).cloned();
        if let Some(slot) = http {
            let guard = slot.lock().await;
            if let Some(session) = guard.as_ref().filter(|session| is_live(&session.client)) {
                return Some(session.client.peer().clone());
            }
        }
        None
    }

    /// Commit one server's fresh list. The result is discarded when a
    /// configuration reload ran meanwhile (the epoch moved), when the server
    /// is gone, or when it is retired. Otherwise the refresh time is recorded;
    /// a list equal to the held one changes nothing else, and a changed list
    /// bumps only this server's generation.
    fn commit_listing(
        &self,
        server: &str,
        observed_epoch: u64,
        tools: HashMap<String, DiscoveredToolMeta>,
        ttl_ms: Option<u64>,
        era: Option<McpEra>,
    ) {
        let retired = self.retired.lock().contains(server);
        let mut state = self.state.write();
        if state.mcp_state_epoch != observed_epoch || retired || !state.effective_config.servers.contains_key(server) {
            return;
        }
        // A successful relist is a refresh: `mcp_status` shows its time.
        state.last_relist_at = Some(SystemTime::now());
        if let Some(era) = era {
            state.server_eras.insert(server.to_string(), era);
        }
        {
            let mut ttl = self.ttl_due.lock();
            match ttl_deadline(ttl_ms) {
                Some(deadline) => {
                    ttl.insert(server.to_string(), deadline);
                }
                None => {
                    ttl.remove(server);
                }
            }
        }
        if state.discovered_tools.get(server) == Some(&tools) {
            return;
        }
        let tool_count = tools.len();
        state.discovered_tools.insert(server.to_string(), tools);
        let generation = state.server_generations.entry(server.to_string()).or_insert(0);
        *generation = generation.saturating_add(1);
        state.discovery_errors.remove(server);
        tracing::debug!(server, tools = tool_count, "MCP tool list changed; catalog republished");
        Self::publish_catalog_snapshot(&mut state, self.spec());
    }
}
