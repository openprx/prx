//! Cross-process MCP runtime-binding provenance and worker baseline alignment.
//!
//! Within a single process, an MCP alias's `binding_digest` hashes the
//! process-local `(mcp_state_epoch, server_generation)` counters together with
//! the canonical effective server configuration so any mid-turn refresh or
//! reconnection invalidates pinned references (ABA protection).
//!
//! Across a parent -> `session-worker` OS process boundary, the worker starts a
//! fresh `McpTool` at epoch 0 while the parent may already be at epoch >= 2 (or
//! a non-zero per-server generation). Sealing [`McpProcessBinding`] inside the
//! authenticated `ProcessCatalogSnapshot` lets the worker align its initial
//! discovery to the parent's counters if and only if its canonical effective
//! server configuration matches the parent's sealed digest bit-for-bit. The
//! baseline is consumed once on initial discovery, so any subsequent refresh or
//! tool-list change inside the worker still advances the counters and
//! invalidates the binding.

use super::McpTool;
use crate::config::{McpConfig, McpServerConfig};
use crate::tools::capability::catalog::{CapabilityCatalog, CatalogScope};
use crate::tools::capability::contract::CapabilityTarget;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

const MAX_PROVENANCE_ENTRIES: usize = 1024;

/// Authenticated cross-process provenance for an MCP catalog entry's
/// `binding_digest`. Carries only a SHA-256 config digest and counter values —
/// never raw launch commands, URLs, headers, or environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpProcessBinding {
    pub config_digest: [u8; 32],
    pub state_epoch: u64,
    pub server_generation: u64,
}

#[derive(Debug, Clone)]
pub(super) struct ProcessServerBaseline {
    pub(super) binding: McpProcessBinding,
    pub(super) expected_state_digest: [u8; 32],
}

#[derive(Debug, Clone)]
pub(super) struct ProcessBaseline {
    pub(super) state_epoch: u64,
    pub(super) servers: HashMap<String, ProcessServerBaseline>,
}

#[derive(Default)]
struct ProvenanceCache {
    entries: HashMap<[u8; 32], McpProcessBinding>,
    order: VecDeque<[u8; 32]>,
}

static PROVENANCE_CACHE: LazyLock<Mutex<ProvenanceCache>> = LazyLock::new(|| Mutex::new(ProvenanceCache::default()));

/// Canonical JSON bytes for an effective MCP server launch configuration.
/// `env` is a `HashMap`; canonicalizing through `serde_json::Value`'s sorted
/// map ensures equivalent configurations hash identically across processes.
pub(super) fn canonical_server_config_bytes(server_config: &McpServerConfig) -> Option<Vec<u8>> {
    serde_json::to_value(server_config)
        .and_then(|value| serde_json::to_vec(&value))
        .ok()
}

/// Process-independent digest of a canonical effective MCP server config.
pub(super) fn config_digest(config_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"prx.mcp.config-binding.v1\0");
    hasher.update(config_bytes);
    hasher.finalize().into()
}

/// Runtime binding digest combining process-local freshness counters with the
/// canonical effective server config.
pub(super) fn state_digest(state_epoch: u64, server_generation: u64, config_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"prx.mcp.runtime-binding.v2\0");
    hasher.update(state_epoch.to_be_bytes());
    hasher.update(server_generation.to_be_bytes());
    hasher.update(config_bytes);
    hasher.finalize().into()
}

/// Record the provenance for a freshly computed `state_digest`.
pub(super) fn record(digest: [u8; 32], binding: McpProcessBinding) {
    let mut cache = PROVENANCE_CACHE.lock();
    if cache.entries.contains_key(&digest) {
        if let Some(pos) = cache.order.iter().position(|existing| existing == &digest) {
            let _ = cache.order.remove(pos);
            cache.order.push_back(digest);
        }
        return;
    }
    while cache.order.len() >= MAX_PROVENANCE_ENTRIES {
        if let Some(oldest) = cache.order.pop_front() {
            cache.entries.remove(&oldest);
        } else {
            break;
        }
    }
    cache.entries.insert(digest, binding);
    cache.order.push_back(digest);
}

/// Look up the in-process provenance for a `state_digest` produced by
/// `McpTool` in this process.
pub(crate) fn lookup(digest: [u8; 32]) -> Option<McpProcessBinding> {
    PROVENANCE_CACHE.lock().entries.get(&digest).copied()
}

/// Align a worker `McpTool`'s initial discovery counters to the parent's sealed
/// baseline for every server whose canonical effective config cryptographically
/// matches both `config_digest` and `expected_state_digest`.
///
/// If no server matches, falls back to the standard epoch increment so nothing
/// can inherit an unverified counter state.
pub(super) fn apply_baseline(baseline: ProcessBaseline, effective_config: &McpConfig, state: &mut super::RuntimeState) {
    let mut verified_generations = HashMap::new();
    for (server, expected) in &baseline.servers {
        let Some(server_config) = effective_config.servers.get(server) else {
            continue;
        };
        let Some(config_bytes) = canonical_server_config_bytes(server_config) else {
            continue;
        };
        if config_digest(&config_bytes) != expected.binding.config_digest {
            continue;
        }
        let candidate = state_digest(baseline.state_epoch, expected.binding.server_generation, &config_bytes);
        if candidate != expected.expected_state_digest {
            continue;
        }
        verified_generations.insert(server.clone(), expected.binding.server_generation);
    }

    if verified_generations.is_empty() {
        state.mcp_state_epoch = state.mcp_state_epoch.saturating_add(1);
        state.server_generations.clear();
        return;
    }

    state.mcp_state_epoch = baseline.state_epoch;
    state.server_generations = verified_generations;
}

impl McpTool {
    /// Seed this worker's uninitialized `McpTool` with the authenticated parent
    /// catalog's MCP runtime-binding provenance.
    ///
    /// Fails closed (installs no baseline) if the tool has already initialized
    /// or if parent catalog entries disagree on the parent's epoch or per-server
    /// binding metadata.
    pub(crate) fn seed_process_baseline(&self, catalog: &CapabilityCatalog) {
        let view = catalog.view(&CatalogScope::default());
        let mut expected_epoch: Option<u64> = None;
        let mut servers: HashMap<String, ProcessServerBaseline> = HashMap::new();

        for entry in view.iter_entries() {
            if entry.family != CapabilityTarget::Mcp {
                continue;
            }
            let (Some(binding), Some(expected_state_digest)) = (entry.mcp_process_binding, entry.binding_digest) else {
                continue;
            };
            if binding.state_epoch == u64::MAX || binding.server_generation == u64::MAX {
                return;
            }
            match expected_epoch {
                Some(epoch) if epoch != binding.state_epoch => {
                    tracing::warn!(
                        server = %entry.namespace,
                        "inconsistent parent MCP state epoch across catalog entries; skipping worker baseline"
                    );
                    return;
                }
                None => expected_epoch = Some(binding.state_epoch),
                Some(_) => {}
            }
            if let Some(existing) = servers.get(&entry.namespace) {
                if existing.binding != binding || existing.expected_state_digest != expected_state_digest {
                    tracing::warn!(
                        server = %entry.namespace,
                        "inconsistent parent MCP server binding across catalog entries; skipping worker baseline"
                    );
                    return;
                }
            } else {
                servers.insert(
                    entry.namespace.clone(),
                    ProcessServerBaseline {
                        binding,
                        expected_state_digest,
                    },
                );
            }
        }

        let Some(state_epoch) = expected_epoch else {
            return;
        };
        if servers.is_empty() {
            return;
        }
        let mut state = self.state.write();
        if state.initialized {
            return;
        }
        state.process_baseline = Some(ProcessBaseline { state_epoch, servers });
    }
}
