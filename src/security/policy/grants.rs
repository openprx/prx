//! Approval grant verification, operation hashing, single-use replay ledger, and gate depth guard.

use super::types::{
    CommandRiskLevel, RUNTIME_APPROVAL_GRANT_ARG, ResourceRiskLevel, command_risk_to_acl, resource_risk_to_acl,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

/// Maximum per-thread nesting depth for synchronous [`super::SideEffectGate`] checks (P3-10).
pub(super) const MAX_GATE_DEPTH: usize = 4;

thread_local! {
    static ACTIVE_GATE_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Scoped RAII tracker enforcing [`MAX_GATE_DEPTH`] on nested gate evaluations.
#[must_use = "hold GateDepthGuard across the entire authorization scope"]
pub(super) struct GateDepthGuard;

impl GateDepthGuard {
    pub(super) fn enter() -> Self {
        ACTIVE_GATE_DEPTH.with(|cell| cell.set(cell.get().saturating_add(1)));
        Self
    }

    pub(super) fn current_depth() -> usize {
        ACTIVE_GATE_DEPTH.with(Cell::get)
    }
}

impl Drop for GateDepthGuard {
    fn drop(&mut self) {
        ACTIVE_GATE_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
    }
}

static V2_GRANT_USAGE_LEDGER: LazyLock<Mutex<HashMap<String, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Atomically claim one execution slot from `grant_id`'s `max_uses` allowance (threat M5).
#[must_use]
pub(super) fn try_consume_v2_grant(grant_id: &str, max_uses: u32) -> bool {
    if max_uses == 0 {
        return false;
    }
    let mut table = V2_GRANT_USAGE_LEDGER.lock();
    let count = table.entry(grant_id.to_owned()).or_insert(0);
    if *count >= max_uses {
        return false;
    }
    *count = count.saturating_add(1);
    true
}

/// Operation-bound runtime or persisted approval token presented to [`super::SideEffectGate`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalGrant {
    pub tool: String,
    pub operation_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_hash_v2: Option<String>,
    pub actor: String,
    pub scope: Option<String>,
    pub expires_at_epoch_secs: Option<i64>,
    #[serde(default)]
    pub v2: Option<crate::acl::approval_grant::ApprovalGrantV2>,
    #[serde(skip)]
    pub v2_verified: bool,
    #[serde(skip)]
    pub caller_principal_id: Option<String>,
}

impl ApprovalGrant {
    /// Construct an unbound legacy grant scoped only to `tool` (rejected for bound operations).
    #[must_use]
    pub fn for_tool(tool: impl Into<String>, actor: impl Into<String>, scope: Option<String>) -> Self {
        Self {
            tool: tool.into(),
            operation_hash: None,
            operation_hash_v2: None,
            actor: actor.into(),
            scope,
            expires_at_epoch_secs: None,
            v2: None,
            v2_verified: false,
            caller_principal_id: None,
        }
    }

    /// Construct a grant bound to `tool` and exact `command` text via 64-bit and 256-bit digests.
    #[must_use]
    pub fn for_command(
        tool: impl Into<String>,
        command: &str,
        actor: impl Into<String>,
        scope: Option<String>,
    ) -> Self {
        let tool_name = tool.into();
        Self {
            operation_hash: Some(command_operation_hash(&tool_name, command)),
            operation_hash_v2: Some(command_operation_hash_v2(&tool_name, command)),
            tool: tool_name,
            actor: actor.into(),
            scope,
            expires_at_epoch_secs: None,
            v2: None,
            v2_verified: false,
            caller_principal_id: None,
        }
    }

    /// Construct a grant bound to `tool` and resource `operation` identifier.
    #[must_use]
    pub fn for_resource_operation(
        tool: impl Into<String>,
        operation: &str,
        actor: impl Into<String>,
        scope: Option<String>,
    ) -> Self {
        let tool_name = tool.into();
        Self {
            operation_hash: Some(resource_operation_hash(&tool_name, operation)),
            operation_hash_v2: Some(resource_operation_hash_v2(&tool_name, operation)),
            tool: tool_name,
            actor: actor.into(),
            scope,
            expires_at_epoch_secs: None,
            v2: None,
            v2_verified: false,
            caller_principal_id: None,
        }
    }

    /// Wrap a cryptographically signed [`crate::acl::approval_grant::ApprovalGrantV2`].
    #[must_use]
    pub fn from_verified_v2(
        tool: impl Into<String>,
        actor: impl Into<String>,
        signed: crate::acl::approval_grant::ApprovalGrantV2,
    ) -> Self {
        Self {
            tool: tool.into(),
            operation_hash: None,
            operation_hash_v2: None,
            actor: actor.into(),
            scope: Some(signed.grant_id.clone()),
            expires_at_epoch_secs: Some(signed.expires_at.timestamp()),
            v2: Some(signed),
            v2_verified: true,
            caller_principal_id: None,
        }
    }

    /// Bind the trusted caller principal identifier for cross-tenant verification (threat M4).
    #[must_use]
    pub fn with_caller_principal_id(mut self, principal_id: Option<String>) -> Self {
        self.caller_principal_id = principal_id;
        self
    }

    /// Mint a time-bounded command grant expiring after `ttl_secs` (minimum 1 second).
    #[must_use]
    pub fn persisted_for_command(
        tool: impl Into<String>,
        command: &str,
        actor: impl Into<String>,
        scope: Option<String>,
        ttl_secs: i64,
    ) -> Self {
        let mut minted = Self::for_command(tool, command, actor, scope);
        minted.expires_at_epoch_secs = Some(chrono::Utc::now().timestamp() + ttl_secs.max(1));
        minted
    }

    /// Derive a persisted background-runner command grant from an authorizing `source` grant.
    #[must_use]
    pub fn persisted_runner_grant(
        runner_tool: impl Into<String>,
        command: &str,
        source: Option<&Self>,
        ttl_secs: i64,
    ) -> Option<Self> {
        let src = source?;
        Some(Self::persisted_for_command(
            runner_tool,
            command,
            src.actor.clone(),
            src.scope.clone(),
            ttl_secs,
        ))
    }

    /// Reconstruct an [`ApprovalGrant`] from injected runtime tool arguments, attaching the
    /// caller principal only when `_prx_scope_vouched` is explicitly `true`.
    #[must_use]
    pub fn from_runtime_args(_tool_name: &str, args: &Value) -> Option<Self> {
        let raw_grant = args.get(RUNTIME_APPROVAL_GRANT_ARG)?;
        let mut parsed = serde_json::from_value::<Self>(raw_grant.clone()).ok()?;
        if args.get("_prx_scope_vouched").and_then(Value::as_bool) == Some(true) {
            parsed.caller_principal_id = args
                .get("_prx_scope")
                .and_then(Value::as_object)
                .and_then(resolve_principal_from_trusted_scope);
        }
        Some(parsed)
    }

    /// Check whether this grant authorizes `command` on `tool_name` at `now_epoch_secs`.
    #[must_use]
    pub fn permits_command(&self, tool_name: &str, command: &str, risk: CommandRiskLevel, now_epoch_secs: i64) -> bool {
        self.matches_bound_operation(
            tool_name,
            command,
            command_risk_to_acl(risk),
            now_epoch_secs,
            command_operation_hash,
            command_operation_hash_v2,
        )
    }

    /// Check whether this grant authorizes `operation` on `tool_name` at `now_epoch_secs`.
    #[must_use]
    pub fn permits_resource_operation(
        &self,
        tool_name: &str,
        operation: &str,
        risk: ResourceRiskLevel,
        now_epoch_secs: i64,
    ) -> bool {
        self.matches_bound_operation(
            tool_name,
            operation,
            resource_risk_to_acl(risk),
            now_epoch_secs,
            resource_operation_hash,
            resource_operation_hash_v2,
        )
    }

    fn matches_bound_operation(
        &self,
        tool_name: &str,
        op_target: &str,
        acl_risk: crate::acl::approval_grant::RiskLevel,
        now_epoch_secs: i64,
        hash_v1: fn(&str, &str) -> u64,
        hash_v2: fn(&str, &str) -> String,
    ) -> bool {
        if self.tool != tool_name {
            return false;
        }
        if self.v2.is_some() {
            return self.check_signed_v2(op_target, acl_risk).is_ok();
        }
        if self
            .expires_at_epoch_secs
            .is_some_and(|deadline| deadline <= now_epoch_secs)
        {
            return false;
        }
        if let Some(digest_256) = &self.operation_hash_v2 {
            return digest_256.as_str() == hash_v2(tool_name, op_target);
        }
        self.operation_hash
            .is_some_and(|digest_64| digest_64 == hash_v1(tool_name, op_target))
    }

    fn check_signed_v2(&self, op_id: &str, risk: crate::acl::approval_grant::RiskLevel) -> Result<(), String> {
        let Some(signed) = self.v2.as_ref() else {
            return Err("missing v2 grant".to_owned());
        };
        signed.refuse_decision_binding().map_err(|err| err.to_string())?;
        let Ok(keyring) = crate::acl::approval_grant::WitnessKeyring::global() else {
            tracing::error!("witness keyring unavailable while verifying v2 approval grant");
            return Err("witness keyring unavailable".to_owned());
        };
        signed
            .verify_for_operation_bound(
                keyring,
                op_id,
                risk,
                self.caller_principal_id.as_deref(),
                chrono::Utc::now(),
            )
            .map_err(|err| {
                tracing::warn!(op_id = %op_id, "rejected v2 approval grant: {err}");
                err.to_string()
            })
    }

    /// Correlation identifier recorded in compliance audit logs.
    #[must_use]
    pub fn audit_grant_id(&self) -> Option<&str> {
        self.v2.as_ref().map(|g| g.grant_id.as_str()).or(self.scope.as_deref())
    }

    /// Trusted subject principal identifier recorded in compliance audit logs.
    #[must_use]
    pub fn audit_principal_id(&self) -> Option<&str> {
        self.caller_principal_id.as_deref()
    }

    #[must_use]
    pub(super) fn v2_single_use_key(&self) -> Option<(&str, u32)> {
        self.v2.as_ref().map(|g| (g.grant_id.as_str(), g.max_uses))
    }

    /// Claim the single-use slot of a signed v2 grant in the process-wide replay ledger.
    #[must_use]
    pub(crate) fn consume_single_use(&self) -> bool {
        self.v2_single_use_key()
            .is_some_and(|(gid, budget)| try_consume_v2_grant(gid, budget))
    }

    #[must_use]
    pub(super) fn command_deny_reason(
        &self,
        tool_name: &str,
        command: &str,
        risk: CommandRiskLevel,
        now: i64,
    ) -> Option<String> {
        (!self.permits_command(tool_name, command, risk, now))
            .then(|| self.explain_rejection(tool_name, command, command_risk_to_acl(risk), now))
    }

    #[must_use]
    pub(super) fn resource_deny_reason(
        &self,
        tool_name: &str,
        operation: &str,
        risk: ResourceRiskLevel,
        now: i64,
    ) -> Option<String> {
        (!self.permits_resource_operation(tool_name, operation, risk, now))
            .then(|| self.explain_rejection(tool_name, operation, resource_risk_to_acl(risk), now))
    }

    fn explain_rejection(
        &self,
        tool_name: &str,
        op_id: &str,
        risk: crate::acl::approval_grant::RiskLevel,
        now: i64,
    ) -> String {
        if self.tool != tool_name {
            return format!("grant tool mismatch (grant={}, requested={tool_name})", self.tool);
        }
        if self.v2.is_some() {
            return match self.check_signed_v2(op_id, risk) {
                Ok(()) => "v2 risk/op mismatch".to_owned(),
                Err(detail) => detail,
            };
        }
        if self.expires_at_epoch_secs.is_some_and(|deadline| deadline <= now) {
            return "grant expired".to_owned();
        }
        if self.operation_hash.is_none() && self.operation_hash_v2.is_none() {
            return "no precise operation binding (operation_hash=None)".to_owned();
        }
        "operation hash mismatch".to_owned()
    }
}

fn resolve_principal_from_trusted_scope(scope: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(explicit_id) = scope
        .get("principal_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit_id.to_owned());
    }

    let channel = scope.get("channel").and_then(Value::as_str).unwrap_or("");
    let sender = scope.get("sender").and_then(Value::as_str).unwrap_or("");
    if channel.is_empty() && sender.is_empty() {
        return None;
    }

    let ws_id = scope.get("workspace_id").and_then(Value::as_str).unwrap_or("local");
    let chat_id = scope.get("chat_id").and_then(Value::as_str).unwrap_or("session");
    Some(
        crate::memory::principal::OwnerPrincipal::new(
            ws_id,
            channel,
            sender,
            chat_id,
            vec![crate::memory::principal::Role::Anonymous],
        )
        .principal_id,
    )
}

fn sha256_domain_digest(tool_name: &str, payload: &str) -> [u8; 32] {
    let mut state = Sha256::new();
    state.update(tool_name.as_bytes());
    state.update(b"\0");
    state.update(payload.as_bytes());
    state.finalize().into()
}

/// Compute the legacy 64-bit big-endian prefix of `SHA-256(tool_name || "\0" || command)`.
#[must_use]
pub fn command_operation_hash(tool_name: &str, command: &str) -> u64 {
    let digest = sha256_domain_digest(tool_name, command);
    let mut head = [0_u8; 8];
    for (dst, src) in head.iter_mut().zip(digest.iter().take(8)) {
        *dst = *src;
    }
    u64::from_be_bytes(head)
}

/// Compute the full 256-bit lowercase hex `SHA-256(tool_name || "\0" || command)` digest (P3-07).
#[must_use]
pub fn command_operation_hash_v2(tool_name: &str, command: &str) -> String {
    let digest = sha256_domain_digest(tool_name, command);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Compute the 64-bit operation digest for a resource mutation.
#[must_use]
pub fn resource_operation_hash(tool_name: &str, operation_name: &str) -> u64 {
    command_operation_hash(tool_name, operation_name)
}

/// Compute the 256-bit lowercase hex operation digest for a resource mutation.
#[must_use]
pub fn resource_operation_hash_v2(tool_name: &str, operation_name: &str) -> String {
    command_operation_hash_v2(tool_name, operation_name)
}
