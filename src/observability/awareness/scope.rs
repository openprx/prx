//! Three-tier access scope, erasure tagging, and redaction helpers for instance awareness (`AWARE-05`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Maximum UTF-8 characters retained in any free-form operational detail or error label.
pub const MAX_AWARENESS_TEXT_CHARS: usize = 256;

/// Three distinct access tiers defined by `AWARE-05`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwarenessAccessTier {
    /// Tier 1: Minimized, de-identified operational metadata within caller authorization.
    Tier1OperationalMetadata,
    /// Tier 2: Authorized lookup context (actual body retrieval remains gated by session/memory APIs).
    Tier2AuthorizedLookup,
    /// Tier 3: Strictly isolated single-session context.
    Tier3IsolatedSessionContext,
}

/// Tag attached to operational entities and event envelopes for synchronous O(N_ring) erasure purge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ErasureTag {
    Workspace(Arc<str>),
    Owner(Arc<str>),
    Account(Arc<str>),
    Conversation(Arc<str>),
    Agent(Arc<str>),
    Session(Arc<str>),
    Run(Arc<str>),
    Message(Arc<str>),
    MemoryKey(Arc<str>),
}

impl ErasureTag {
    /// Hash a Ramflux account identifier so raw account credentials/IDs never enter awareness memory.
    #[must_use]
    pub fn rf_account(account_id: &str) -> Self {
        Self::Account(Arc::from(crate::security::ramflux_aead::id_hash(account_id)))
    }

    /// Hash a Ramflux conversation identifier consistently with Ramflux storage layout.
    #[must_use]
    pub fn rf_conversation(conversation_id: &str) -> Self {
        Self::Conversation(Arc::from(crate::security::ramflux_aead::id_hash(conversation_id)))
    }
}

/// Visibility and erasure stamp carried on every awareness entity and event envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessEntityScope {
    /// Workspace identifier (`None` only for process-global daemon/gateway health).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<Arc<str>>,
    /// Owning principal (`None` only for non-sensitive instance-level daemon/provider/channel status).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<Arc<str>>,
    /// Project isolation boundary (`proj-<hex>` or `"personal"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Arc<str>>,
    /// Hashed channel/bridge account identifier (`id_hash(rf_account_id)` or channel key).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_hash: Option<Arc<str>>,
    /// Session key (`chat:<uuid>`, `ramflux:...`, `cron:...`, `xin:...`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<Arc<str>>,
    /// Named agent key (`"main"` or configured `[agents.<name>]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<Arc<str>>,
    /// Additional explicit erasure tags (run IDs, message IDs, memory keys, conversation hashes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub erasure_tags: Vec<ErasureTag>,
}

impl AwarenessEntityScope {
    /// Non-sensitive instance-wide operational status (e.g. `gateway`, `daemon`, provider circuit).
    #[must_use]
    pub fn system_global(workspace_id: Option<Arc<str>>) -> Self {
        Self {
            workspace_id,
            ..Self::default()
        }
    }

    /// Operational status owned by a specific principal inside a workspace.
    #[must_use]
    pub fn for_owner(workspace_id: impl Into<Arc<str>>, owner_id: impl Into<Arc<str>>) -> Self {
        Self {
            workspace_id: Some(workspace_id.into()),
            owner_id: Some(owner_id.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_project(mut self, project_id: impl Into<Arc<str>>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    #[must_use]
    pub fn with_account_hash(mut self, account_hash: impl Into<Arc<str>>) -> Self {
        self.account_hash = Some(account_hash.into());
        self
    }

    #[must_use]
    pub fn with_rf_account(mut self, raw_account_id: &str) -> Self {
        let hashed: Arc<str> = Arc::from(crate::security::ramflux_aead::id_hash(raw_account_id));
        self.account_hash = Some(Arc::clone(&hashed));
        self.erasure_tags.push(ErasureTag::Account(hashed));
        self
    }

    #[must_use]
    pub fn with_session(mut self, session_key: impl Into<Arc<str>>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    #[must_use]
    pub fn with_agent(mut self, agent_id: impl Into<Arc<str>>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    #[must_use]
    pub fn with_erasure_tag(mut self, tag: ErasureTag) -> Self {
        if !self.erasure_tags.contains(&tag) {
            self.erasure_tags.push(tag);
        }
        self
    }

    /// Whether this entity matches any tag in an erasure purge batch.
    #[must_use]
    pub fn matches_any_erasure_tag(
        &self,
        tags: &[ErasureTag],
        entity_id: &str,
        correlation_id: Option<&str>,
        worker_run_id: Option<&str>,
    ) -> bool {
        tags.iter()
            .any(|tag| self.matches_erasure_tag(tag, entity_id, correlation_id, worker_run_id))
    }

    #[must_use]
    pub fn matches_erasure_tag(
        &self,
        tag: &ErasureTag,
        entity_id: &str,
        correlation_id: Option<&str>,
        worker_run_id: Option<&str>,
    ) -> bool {
        if self.erasure_tags.contains(tag) {
            return true;
        }
        match tag {
            ErasureTag::Workspace(ws) => self.workspace_id.as_deref() == Some(ws.as_ref()),
            ErasureTag::Owner(owner) => self.owner_id.as_deref() == Some(owner.as_ref()),
            ErasureTag::Account(acc) => {
                self.account_hash.as_deref() == Some(acc.as_ref())
                    || entity_id
                        .strip_prefix("channel:ramflux:")
                        .is_some_and(|suffix| suffix == acc.as_ref())
                    || entity_id
                        .strip_prefix("ramflux:")
                        .is_some_and(|suffix| suffix == acc.as_ref())
            }
            ErasureTag::Conversation(conv) => entity_id.contains(conv.as_ref()),
            ErasureTag::Agent(agent) => self.agent_id.as_deref() == Some(agent.as_ref()),
            ErasureTag::Session(session) => self.session_key.as_deref() == Some(session.as_ref()),
            ErasureTag::Run(run) => {
                correlation_id == Some(run.as_ref())
                    || worker_run_id == Some(run.as_ref())
                    || entity_id
                        .strip_prefix("flow:")
                        .is_some_and(|suffix| suffix == run.as_ref())
                    || entity_id
                        .strip_prefix("work:")
                        .is_some_and(|suffix| suffix == run.as_ref())
            }
            ErasureTag::Message(msg) => {
                correlation_id == Some(msg.as_ref())
                    || entity_id
                        .strip_prefix("msg:")
                        .is_some_and(|suffix| suffix == msg.as_ref())
            }
            ErasureTag::MemoryKey(key) => entity_id
                .strip_prefix("memory:")
                .is_some_and(|suffix| suffix == key.as_ref()),
        }
    }
}

/// Caller authorization scope evaluated BEFORE snapshot assembly, replay, live fanout, or lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwarenessCallerScope {
    pub owner_id: Arc<str>,
    pub workspace_id: Arc<str>,
    /// When `Some`, restricts project-tagged entities to this project.
    pub project_id: Option<Arc<str>>,
    /// When `Some`, restricts account-tagged entities to this explicit allowlist of account hashes.
    pub allowed_accounts: Option<BTreeSet<Arc<str>>>,
    /// When `Some`, restricts session-tagged entities to this explicit allowlist of session keys.
    pub allowed_sessions: Option<BTreeSet<Arc<str>>>,
    pub tier: AwarenessAccessTier,
    /// Whether non-sensitive system-wide entities (`owner_id == None`) in this workspace are visible.
    pub include_system_global: bool,
}

impl AwarenessCallerScope {
    /// Tier-1 operational observer scope for an authenticated gateway principal (e.g. install owner).
    #[must_use]
    pub fn tier1_owner(workspace_id: impl Into<Arc<str>>, owner_id: impl Into<Arc<str>>) -> Self {
        Self {
            owner_id: owner_id.into(),
            workspace_id: workspace_id.into(),
            project_id: None,
            allowed_accounts: None,
            allowed_sessions: None,
            tier: AwarenessAccessTier::Tier1OperationalMetadata,
            include_system_global: true,
        }
    }

    /// Tier-2 authorized lookup scope for an authenticated principal.
    #[must_use]
    pub fn tier2_lookup(workspace_id: impl Into<Arc<str>>, owner_id: impl Into<Arc<str>>) -> Self {
        Self {
            tier: AwarenessAccessTier::Tier2AuthorizedLookup,
            ..Self::tier1_owner(workspace_id, owner_id)
        }
    }

    /// Tier-3 isolated single-session scope.
    #[must_use]
    pub fn tier3_isolated_session(
        workspace_id: impl Into<Arc<str>>,
        owner_id: impl Into<Arc<str>>,
        session_key: impl Into<Arc<str>>,
    ) -> Self {
        let mut sessions = BTreeSet::new();
        sessions.insert(session_key.into());
        Self {
            owner_id: owner_id.into(),
            workspace_id: workspace_id.into(),
            project_id: None,
            allowed_accounts: None,
            allowed_sessions: Some(sessions),
            tier: AwarenessAccessTier::Tier3IsolatedSessionContext,
            include_system_global: false,
        }
    }

    #[must_use]
    pub fn with_project(mut self, project_id: impl Into<Arc<str>>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    #[must_use]
    pub fn with_allowed_accounts<I, S>(mut self, accounts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Arc<str>>,
    {
        self.allowed_accounts = Some(accounts.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn with_allowed_sessions<I, S>(mut self, sessions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Arc<str>>,
    {
        self.allowed_sessions = Some(sessions.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub const fn without_system_global(mut self) -> Self {
        self.include_system_global = false;
        self
    }

    /// Enforce `AWARE-05` scope boundary: returns `true` iff this caller is authorized to observe `entity`.
    #[must_use]
    pub fn permits(&self, entity: &AwarenessEntityScope) -> bool {
        if let Some(ws) = entity.workspace_id.as_ref()
            && ws.as_ref() != self.workspace_id.as_ref()
        {
            return false;
        }

        match entity.owner_id.as_ref() {
            Some(owner) => {
                if owner.as_ref() != self.owner_id.as_ref() {
                    return false;
                }
            }
            None => {
                if !self.include_system_global {
                    return false;
                }
            }
        }

        if self.tier == AwarenessAccessTier::Tier3IsolatedSessionContext {
            let Some(allowed_sessions) = self.allowed_sessions.as_ref() else {
                return false;
            };
            let Some(session_key) = entity.session_key.as_ref() else {
                return false;
            };
            if !allowed_sessions.contains(session_key) {
                return false;
            }
        }

        if let Some(caller_proj) = self.project_id.as_ref()
            && let Some(entity_proj) = entity.project_id.as_ref()
            && caller_proj != entity_proj
        {
            return false;
        }

        if let Some(allowed_accounts) = self.allowed_accounts.as_ref()
            && let Some(entity_account) = entity.account_hash.as_ref()
            && !allowed_accounts.contains(entity_account)
        {
            return false;
        }

        if let Some(allowed_sessions) = self.allowed_sessions.as_ref()
            && let Some(entity_session) = entity.session_key.as_ref()
            && !allowed_sessions.contains(entity_session)
        {
            return false;
        }

        true
    }
}

/// Sanitize any free-form label, provider target, URL, or error summary entering awareness payloads:
/// 1. Strips URL `user:password@` authorities via `redact_endpoint_userinfo`.
/// 2. Redacts recognized API keys/tokens and URL query/fragment secrets via `redact_provider_text` & `redact_secrets`.
/// 3. Masks any `aw_<hex>` or 64-hex loopback observer tokens.
/// 4. Bounds total length to [`MAX_AWARENESS_TEXT_CHARS`] characters cleanly on UTF-8 boundaries.
#[must_use]
pub fn sanitize_awareness_text(raw: &str) -> String {
    let without_userinfo = crate::providers::redact_endpoint_userinfo(raw);
    let provider_redacted = crate::security::redaction::redact_provider_text(&without_userinfo);
    let secrets_redacted = crate::security::redaction::redact_secrets(&provider_redacted);
    let masked = mask_awareness_tokens(&secrets_redacted);
    truncate_chars(&masked, MAX_AWARENESS_TEXT_CHARS)
}

#[must_use]
pub fn sanitize_optional_text(raw: Option<&str>) -> Option<String> {
    raw.map(sanitize_awareness_text).filter(|s| !s.is_empty())
}

fn mask_awareness_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after_prefix) = rest.strip_prefix("aw_").or_else(|| rest.strip_prefix("prx_")) {
            let hex_len = after_prefix.bytes().take_while(u8::is_ascii_hexdigit).count();
            if hex_len >= 32 {
                out.push_str("[REDACTED]");
                rest = after_prefix.get(hex_len..).unwrap_or_default();
                continue;
            }
        }
        // Also mask bare 64-character hex bearer/token values while preserving `ramflux:<sha256>` / `sha256:<hex>` digests.
        let hex_run = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        let preceded_by_digest_ns = out.ends_with("ramflux:") || out.ends_with("sha256:");
        let prev_is_ident = out
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        let next_is_ident = rest
            .get(hex_run..)
            .and_then(|tail| tail.chars().next())
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        if hex_run == 64 && !preceded_by_digest_ns && !prev_is_ident && !next_is_ident {
            out.push_str("[REDACTED]");
            rest = rest.get(64..).unwrap_or_default();
            continue;
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = rest.get(ch.len_utf8()..).unwrap_or_default();
        } else {
            break;
        }
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let kept: String = head.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{kept}...")
    } else {
        head
    }
}
