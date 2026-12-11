#![cfg(test)]

use super::*;
use chrono::Utc;
use serde_json::json;

/// Install (once) an in-memory process-global witness keyring so the
/// production gate path (`WitnessKeyring::global()`) verifies against the
/// same key the test signs with — no `$HOME`, filesystem, or `unsafe` env
/// mutation. Returns that keyring.
fn global_keyring_guard() -> &'static crate::acl::approval_grant::WitnessKeyring {
    crate::acl::approval_grant::WitnessKeyring::global_for_tests()
}

fn default_policy() -> SecurityPolicy {
    SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    }
}

fn readonly_policy() -> SecurityPolicy {
    SecurityPolicy {
        autonomy: AutonomyLevel::ReadOnly,
        ..SecurityPolicy::default()
    }
}

fn full_policy() -> SecurityPolicy {
    SecurityPolicy {
        autonomy: AutonomyLevel::Full,
        ..SecurityPolicy::default()
    }
}

// ── AutonomyLevel ────────────────────────────────────────

#[test]
fn autonomy_default_is_full() {
    assert_eq!(AutonomyLevel::default(), AutonomyLevel::Full);
}

#[test]
fn autonomy_serde_roundtrip() {
    let json = serde_json::to_string(&AutonomyLevel::Full).unwrap();
    assert_eq!(json, "\"full\"");
    let parsed: AutonomyLevel = serde_json::from_str("\"readonly\"").unwrap();
    assert_eq!(parsed, AutonomyLevel::ReadOnly);
    let parsed2: AutonomyLevel = serde_json::from_str("\"supervised\"").unwrap();
    assert_eq!(parsed2, AutonomyLevel::Supervised);
    let alias: AutonomyLevel = serde_json::from_str("\"read_only\"").unwrap();
    assert_eq!(alias, AutonomyLevel::ReadOnly);
    assert_eq!(serde_json::to_string(&alias).unwrap(), "\"readonly\"");
}

#[test]
fn can_act_readonly_false() {
    assert!(!readonly_policy().can_act());
}

#[test]
fn can_act_supervised_true() {
    assert!(default_policy().can_act());
}

#[test]
fn can_act_full_true() {
    assert!(full_policy().can_act());
}

#[test]
fn enforce_tool_operation_read_allowed_in_readonly_mode() {
    let p = readonly_policy();
    assert!(p.enforce_tool_operation(ToolOperation::Read, "memory_recall").is_ok());
}

#[test]
fn enforce_tool_operation_act_blocked_in_readonly_mode() {
    let p = readonly_policy();
    let err = p
        .enforce_tool_operation(ToolOperation::Act, "memory_store")
        .unwrap_err();
    assert!(err.contains("read-only mode"));
}

#[test]
fn enforce_tool_operation_redacts_secrets_in_readonly_error() {
    // BUG-D1-02: the read-only deny reason embeds the operation_name, which
    // can carry credentials. The returned Err must not leak the plaintext.
    let p = readonly_policy();
    let err = p
        .enforce_tool_operation(ToolOperation::Act, "memory_store --password=topsecret")
        .unwrap_err();
    assert!(err.contains("read-only mode"));
    assert!(
        !err.contains("topsecret"),
        "secret must be redacted in policy error: {err}"
    );
    assert!(err.contains("[REDACTED]"));
}

#[test]
fn authorize_command_execution_redacts_secrets_in_disallowed_error() {
    // BUG-D1-02: a command rejected by the policy surfaces the raw command
    // in the returned Err (propagated via `?` to stderr). Redact the secrets.
    // Phase 1: the per-command allowlist is gone, so to exercise the
    // "not allowed by security policy" deny path we use read-only mode, which
    // rejects every command outright.
    let p = SecurityPolicy {
        autonomy: AutonomyLevel::ReadOnly,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&p);
    let err = gate
        .authorize_command_execution("shell", "deploy --token=supersecret", None)
        .unwrap_err();
    assert!(err.contains("not allowed by security policy"));
    assert!(
        !err.contains("supersecret"),
        "secret must be redacted in policy error: {err}"
    );
    assert!(err.contains("[REDACTED]"));
}

#[test]
fn authorize_resource_operation_redacts_secrets_in_approval_error() {
    // BUG-D1-02: the approval-required deny reason embeds operation_name; it
    // can carry credentials, so the returned Err must be redacted.
    let p = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&p);
    let err = gate
        .authorize_resource_operation(
            "subagents",
            "subagents:spawn token=leakedvalue",
            ResourceRiskLevel::Medium,
            None,
        )
        .unwrap_err();
    assert!(err.contains("runtime approval grant"));
    assert!(
        !err.contains("leakedvalue"),
        "secret must be redacted in policy error: {err}"
    );
    assert!(err.contains("[REDACTED]"));
}

/// Autonomy is the only gate on an Act operation. Nothing rations how many
/// of them may run per unit of time, so a policy that permits acting at all
/// permits acting repeatedly.
#[test]
fn enforce_tool_operation_act_is_not_rationed() {
    let p = default_policy();
    for _ in 0..64 {
        p.enforce_tool_operation(ToolOperation::Act, "memory_store")
            .expect("test: an Act operation must never be refused for volume");
    }
}

#[test]
fn side_effect_gate_requires_matching_approval_grant_for_medium_risk_command() {
    let p = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&p);

    let denied = gate.authorize_command_execution("shell", "touch file.txt", None);
    assert!(denied.unwrap_err().contains("runtime approval grant"));

    let wrong_tool = ApprovalGrant::for_tool("cron", "test", None);
    let denied = gate.authorize_command_execution("shell", "touch file.txt", Some(&wrong_tool));
    assert!(denied.unwrap_err().contains("runtime approval grant"));

    let broad_tool_grant = ApprovalGrant::for_tool("shell", "test", None);
    let denied = gate.authorize_command_execution("shell", "touch file.txt", Some(&broad_tool_grant));
    assert!(denied.unwrap_err().contains("runtime approval grant"));

    let grant = ApprovalGrant::for_command("shell", "touch file.txt", "test", None);
    assert_eq!(
        gate.authorize_command_execution("shell", "touch file.txt", Some(&grant))
            .unwrap(),
        CommandRiskLevel::Medium
    );
}

#[test]
fn approval_grant_command_hash_binds_to_command_content() {
    let p = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&p);
    let grant = ApprovalGrant::for_command("shell", "touch approved.txt", "test", None);

    assert!(
        gate.authorize_command_execution("shell", "touch other.txt", Some(&grant))
            .unwrap_err()
            .contains("runtime approval grant")
    );
    assert_eq!(
        gate.authorize_command_execution("shell", "touch approved.txt", Some(&grant))
            .unwrap(),
        CommandRiskLevel::Medium
    );
}

#[test]
fn side_effect_gate_resource_operation_obeys_readonly_and_medium_grants() {
    let readonly = readonly_policy();
    let readonly_gate = SideEffectGate::new(&readonly);
    let denied = readonly_gate
        .authorize_resource_operation(
            "sessions_send",
            "sessions_send:steer:run-1",
            ResourceRiskLevel::Low,
            None,
        )
        .unwrap_err();
    assert!(denied.contains("read-only mode"));

    let supervised = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let supervised_gate = SideEffectGate::new(&supervised);
    let denied = supervised_gate
        .authorize_resource_operation("subagents", "subagents:kill:run-1", ResourceRiskLevel::Medium, None)
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));

    let wrong_operation = ApprovalGrant::for_resource_operation("subagents", "subagents:kill:run-2", "test", None);
    let denied = supervised_gate
        .authorize_resource_operation(
            "subagents",
            "subagents:kill:run-1",
            ResourceRiskLevel::Medium,
            Some(&wrong_operation),
        )
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));

    let broad_tool_grant = ApprovalGrant::for_tool("subagents", "test", None);
    let denied = supervised_gate
        .authorize_resource_operation(
            "subagents",
            "subagents:kill:run-1",
            ResourceRiskLevel::Medium,
            Some(&broad_tool_grant),
        )
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));

    let grant = ApprovalGrant::for_resource_operation("subagents", "subagents:kill:run-1", "test", None);
    assert_eq!(
        supervised_gate
            .authorize_resource_operation(
                "subagents",
                "subagents:kill:run-1",
                ResourceRiskLevel::Medium,
                Some(&grant),
            )
            .unwrap(),
        ResourceRiskLevel::Medium
    );
}

// Phase 1: `block_high_risk_commands` was removed; `full` now authorizes every
// resource operation (including high-risk) unconditionally, so the former
// `side_effect_gate_blocks_high_risk_resource_when_policy_blocks_high` test no
// longer has a behavior to assert and was deleted.

#[test]
fn side_effect_gate_accepts_verified_v2_resource_grant_only() {
    use crate::acl::approval_grant::{ApprovalGrantV2, IssuerAuthority, RiskLevel, Subject, WitnessKeyring};

    // The gate re-verifies against the process-global keyring, so the grant
    // must be signed by that same key. Pin it to a temp file.
    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().unwrap();
    let grant = ApprovalGrantV2::issue_one_shot(
        keyring,
        Subject {
            agent_id: "prx:test:agent".to_string(),
            principal_id: "telegram:alice".to_string(),
            owner_id: "owner:alice".to_string(),
            workspace_id: "workspace".to_string(),
            session_key: Some("session-a".to_string()),
        },
        IssuerAuthority::HumanReview,
        "nodes:exec:n1",
        RiskLevel::High,
    )
    .unwrap();
    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);

    // A tampered grant (signature won't verify against the keyring) is
    // rejected regardless of any wire flag.
    let mut tampered_inner = grant.clone();
    tampered_inner.capability.op_id = "nodes:exec:n2".to_string();
    let tampered = ApprovalGrant {
        tool: "nodes".to_string(),
        operation_hash: None,
        operation_hash_v2: None,
        actor: "test".to_string(),
        scope: Some(grant.grant_id.clone()),
        expires_at_epoch_secs: Some(grant.expires_at.timestamp()),
        v2: Some(tampered_inner),
        v2_verified: true, // even an attacker-set "verified" flag must not help
        caller_principal_id: Some("telegram:alice".to_string()),
    };
    let denied = gate
        .authorize_resource_operation("nodes", "nodes:exec:n1", ResourceRiskLevel::High, Some(&tampered))
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));

    // A properly signed grant, bound to the matching caller principal, is
    // honoured through the real gate verification path (calls
    // `verify_for_operation_bound` against the global keyring).
    let verified = ApprovalGrant::from_verified_v2("nodes", "test", grant)
        .with_caller_principal_id(Some("telegram:alice".to_string()));
    assert_eq!(
        gate.authorize_resource_operation("nodes", "nodes:exec:n1", ResourceRiskLevel::High, Some(&verified))
            .unwrap(),
        ResourceRiskLevel::High
    );
}

/// Issue a signed v2 grant exactly as the agent loop does, serialize it into
/// a tool-call args object (the trust boundary), then re-read it through
/// `from_runtime_args` and feed it to the gate — i.e. the full production
/// chain: loop-sign → JSON → tool deserialize → gate verify.
fn issue_v2_into_args(
    op_id: &str,
    risk: crate::acl::approval_grant::RiskLevel,
    scope_principal: &str,
) -> serde_json::Value {
    use crate::acl::approval_grant::{ApprovalGrantV2, IssuerAuthority, Subject, WitnessKeyring};

    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().unwrap();
    let grant = ApprovalGrantV2::issue_one_shot(
        keyring,
        Subject {
            agent_id: "prx:agent:telegram".to_string(),
            principal_id: "telegram:alice".to_string(),
            owner_id: "owner:ws:telegram:alice".to_string(),
            workspace_id: "ws".to_string(),
            session_key: Some("chat-1".to_string()),
        },
        IssuerAuthority::HumanReview,
        op_id,
        risk,
    )
    .unwrap();
    // The loop wraps with from_verified_v2 then serializes; `v2_verified` is
    // `#[serde(skip)]` so it never reaches the wire.
    let wrapped = ApprovalGrant::from_verified_v2("file_write", "approval_manager", grant);
    let grant_json = serde_json::to_value(&wrapped).unwrap();
    json!({
        RUNTIME_APPROVAL_GRANT_ARG: grant_json,
        "_prx_scope_vouched": true,
        "_prx_scope": { "principal_id": scope_principal },
    })
}

#[test]
fn v2_grant_end_to_end_through_runtime_args_reaches_gate() {
    let op = "file_write:write:abcd";
    let args = issue_v2_into_args(op, crate::acl::approval_grant::RiskLevel::Medium, "telegram:alice");

    // The deserialized grant must NOT carry a trusted `v2_verified` flag.
    let grant = ApprovalGrant::from_runtime_args("file_write", &args).expect("grant present");
    assert!(!grant.v2_verified, "v2_verified must never survive deserialization");
    assert_eq!(grant.caller_principal_id.as_deref(), Some("telegram:alice"));
    assert!(grant.v2.is_some());

    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);
    // Full chain authorizes: gate re-verifies signature + principal binding.
    assert_eq!(
        gate.authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .unwrap(),
        ResourceRiskLevel::Medium
    );
}

#[test]
fn try_consume_v2_grant_enforces_max_uses() {
    // Direct ledger test (no keyring/env needed): a unique grant_id with
    // max_uses=2 is consumable exactly twice, then denied (M5). max_uses=0 is
    // never consumable.
    let gid = format!("grant-test-{}", uuid::Uuid::now_v7());
    assert!(try_consume_v2_grant(&gid, 2), "1st consume must succeed");
    assert!(try_consume_v2_grant(&gid, 2), "2nd consume must succeed");
    assert!(!try_consume_v2_grant(&gid, 2), "3rd consume must be denied (exhausted)");

    let zero = format!("grant-test-zero-{}", uuid::Uuid::now_v7());
    assert!(!try_consume_v2_grant(&zero, 0), "max_uses=0 must never consume");
}

#[test]
fn gate_denies_single_use_v2_grant_on_replay() {
    // M5 replay defense end-to-end: a single-use (max_uses=1) v2 grant is
    // allowed exactly once through the gate; a second authorization of the
    // SAME grant within the validity window is denied (uses exhausted).
    let op = "file_write:write:single-use-replay";
    let args = issue_v2_into_args(op, crate::acl::approval_grant::RiskLevel::Medium, "telegram:alice");
    let grant = ApprovalGrant::from_runtime_args("file_write", &args).expect("grant present");
    assert_eq!(
        grant.v2.as_ref().map(|g| g.max_uses),
        Some(1),
        "runtime grants are single-use by default"
    );

    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };

    let first = SideEffectGate::new(&policy).authorize_resource_operation(
        "file_write",
        op,
        ResourceRiskLevel::Medium,
        Some(&grant),
    );
    assert!(first.is_ok(), "first use of a single-use grant must be allowed");

    let second = SideEffectGate::new(&policy).authorize_resource_operation(
        "file_write",
        op,
        ResourceRiskLevel::Medium,
        Some(&grant),
    );
    assert!(
        second.is_err(),
        "second use of a single-use grant must be denied (replay)"
    );
}

#[test]
fn v2_glob_grant_matches_resolved_op_through_gate() {
    use crate::acl::approval_grant::{ApprovalGrantV2, IssuerAuthority, OpIdMatch, RiskLevel, Subject, WitnessKeyring};

    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().unwrap();
    // Loop issues a tool+verb glob (file_write derives its real op-id from
    // the canonicalized resolved path, which the loop cannot reproduce).
    let grant = ApprovalGrantV2::issue_one_shot_match(
        keyring,
        Subject {
            agent_id: "prx:agent:telegram".to_string(),
            principal_id: "telegram:alice".to_string(),
            owner_id: "owner:ws:telegram:alice".to_string(),
            workspace_id: "ws".to_string(),
            session_key: Some("chat-1".to_string()),
        },
        IssuerAuthority::HumanReview,
        "file_write:write:*",
        OpIdMatch::GlobPattern("file_write:write:*".to_string()),
        RiskLevel::Medium,
    )
    .unwrap();
    let wrapped = ApprovalGrant::from_verified_v2("file_write", "approval_manager", grant);
    let args = json!({
        RUNTIME_APPROVAL_GRANT_ARG: serde_json::to_value(&wrapped).unwrap(),
        "_prx_scope_vouched": true,
        "_prx_scope": { "principal_id": "telegram:alice" },
    });
    let read = ApprovalGrant::from_runtime_args("file_write", &args).expect("grant present");

    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);
    // The tool's resolved op-id (e.g. file_write:write:<sha16>) must be
    // authorized by the glob.
    let resolved_op = "file_write:write:0123456789abcdef";
    assert_eq!(
        gate.authorize_resource_operation("file_write", resolved_op, ResourceRiskLevel::Medium, Some(&read))
            .unwrap(),
        ResourceRiskLevel::Medium
    );
    // But a different tool/verb op is NOT covered by the glob.
    let other = gate
        .authorize_resource_operation(
            "file_write",
            "file_write:delete:0123",
            ResourceRiskLevel::Medium,
            Some(&read),
        )
        .unwrap_err();
    assert!(other.contains("runtime approval grant"));
}

#[test]
fn v2_grant_cross_tenant_rejected_through_runtime_args() {
    let op = "file_write:write:abcd";
    // Grant subject is telegram:alice, but the trusted scope says the caller
    // is telegram:mallory — M4 cross-tenant reuse must be denied.
    let args = issue_v2_into_args(op, crate::acl::approval_grant::RiskLevel::Medium, "telegram:mallory");
    let grant = ApprovalGrant::from_runtime_args("file_write", &args).expect("grant present");
    assert_eq!(grant.caller_principal_id.as_deref(), Some("telegram:mallory"));

    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);
    let denied = gate
        .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));
}

#[test]
fn p3_07_for_command_binds_256bit_v2_digest() {
    // for_command now mints a 256-bit (SHA-256) v2 digest as well as the
    // legacy 64-bit one.
    let grant = ApprovalGrant::for_command("shell", "rm -rf /tmp/x", "policy", None);
    let v2 = grant.operation_hash_v2.as_deref().expect("v2 digest must be present");
    // SHA-256 hex is exactly 64 hex chars (256 bits).
    assert_eq!(v2.len(), 64, "expected 256-bit hex digest, got {v2}");
    assert!(v2.chars().all(|c| c.is_ascii_hexdigit()));
    // v2 digest equals the standalone helper for the same input...
    assert_eq!(v2, command_operation_hash_v2("shell", "rm -rf /tmp/x"));
    // ...and differs for a different command (second-preimage binding).
    assert_ne!(v2, command_operation_hash_v2("shell", "rm -rf /tmp/y"));
}

#[test]
fn p3_07_v2_digest_binds_command_and_rejects_mismatch() {
    let now = Utc::now().timestamp();
    let grant = ApprovalGrant::for_command("shell", "echo hi", "policy", None);
    // The v2-bound grant authorizes the exact command it was minted for.
    assert!(grant.permits_command("shell", "echo hi", CommandRiskLevel::Low, now));
    // A different command (which would collide only on a 64-bit truncation
    // attack) is rejected by the 256-bit binding.
    assert!(!grant.permits_command("shell", "echo bye", CommandRiskLevel::Low, now));
    // Wrong tool is rejected too.
    assert!(!grant.permits_command("other", "echo hi", CommandRiskLevel::Low, now));
}

#[test]
fn p3_07_v1_only_grant_still_verifies_via_fallback() {
    // Simulate a legacy grant persisted before v2 existed: it carries only
    // the 64-bit digest. Verification must fall back to v1 and still bind.
    let now = Utc::now().timestamp();
    let mut legacy = ApprovalGrant::for_command("shell", "ls -la", "policy", None);
    legacy.operation_hash_v2 = None; // pre-v2 on-disk shape
    assert!(legacy.operation_hash.is_some(), "v1 digest preserved");
    assert!(legacy.permits_command("shell", "ls -la", CommandRiskLevel::Low, now));
    assert!(!legacy.permits_command("shell", "ls -l", CommandRiskLevel::Low, now));
}

#[test]
fn p3_07_v1_grant_json_without_v2_field_deserializes() {
    // d08 backward compatibility: a serialized v1 grant that predates the
    // operation_hash_v2 field must still deserialize (serde default = None).
    let json = r#"{
            "tool": "shell",
            "operation_hash": 305419896,
            "actor": "policy",
            "scope": null,
            "expires_at_epoch_secs": null
        }"#;
    let grant: ApprovalGrant = serde_json::from_str(json).expect("v1 grant deserializes");
    assert_eq!(grant.operation_hash, Some(305_419_896));
    assert_eq!(grant.operation_hash_v2, None);
    // A v1-only grant also serializes without emitting the v2 field.
    let out = serde_json::to_string(&grant).expect("serialize");
    assert!(
        !out.contains("operation_hash_v2"),
        "v1 grant must not emit v2 field: {out}"
    );
}

#[test]
fn p3_10_gate_denies_when_reentrancy_depth_exceeded() {
    // Full autonomy so a benign command is otherwise authorized; the only
    // reason to deny here must be the re-entrancy depth bound.
    let mut autonomy = crate::config::AutonomyConfig::default();
    autonomy.level = AutonomyLevel::Full;
    let policy = SecurityPolicy::from_config(&autonomy, std::path::Path::new("/tmp"));

    // `cargo test` reuses worker threads, and GATE_DEPTH is thread-local, so
    // a previously-aborted test could have left a non-zero residual depth on
    // this thread. Snapshot it and restore deterministically at the end so
    // this test neither sees stale state nor leaks state into sibling tests.
    let baseline = GateDepthGuard::current_depth();

    // Hold MAX_GATE_DEPTH active depth guards on top of the baseline; the
    // next gate call enters one level deeper and must be denied. The guards
    // are dropped explicitly below (and on panic via RAII) so depth returns
    // to `baseline`.
    let mut guards = Vec::new();
    for _ in 0..=(MAX_GATE_DEPTH - baseline.min(MAX_GATE_DEPTH)) {
        guards.push(GateDepthGuard::enter());
    }
    let denied = SideEffectGate::new(&policy)
        .authorize_command_execution("shell", "ls", None)
        .unwrap_err();
    assert!(denied.contains("re-entrancy depth"), "{denied}");
    drop(guards);

    // Back at `baseline` depth: a fresh authorization is accepted again,
    // proving the guard restores state (the gate enters exactly one level).
    assert_eq!(GateDepthGuard::current_depth(), baseline);
    assert!(
        SideEffectGate::new(&policy)
            .authorize_command_execution("shell", "ls", None)
            .is_ok()
    );
    assert_eq!(
        GateDepthGuard::current_depth(),
        baseline,
        "gate authorization must not leak depth"
    );
}

#[test]
fn gate_denies_op_with_no_precise_binding() {
    // operation_hash = None AND v2 = None => deny (d08 tightened default).
    let wildcard = ApprovalGrant::for_tool("file_write", "approval_manager", None);
    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);
    let denied = gate
        .authorize_resource_operation(
            "file_write",
            "file_write:write:abcd",
            ResourceRiskLevel::Medium,
            Some(&wildcard),
        )
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));
}

#[test]
fn v2_grant_expired_and_revoked_rejected_through_gate() {
    use crate::acl::approval_grant::{
        ApprovalGrantV2, IssuerAuthority, RiskLevel, Subject, WitnessKeyring, sign_grant,
    };

    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().unwrap();
    let subject = Subject {
        agent_id: "prx:agent:telegram".to_string(),
        principal_id: "telegram:alice".to_string(),
        owner_id: "owner:ws:telegram:alice".to_string(),
        workspace_id: "ws".to_string(),
        session_key: Some("chat-1".to_string()),
    };
    let op = "file_write:write:expired";

    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        ..SecurityPolicy::default()
    };
    let gate = SideEffectGate::new(&policy);

    // Expired: backdate the window and re-sign so the signature is valid but
    // the temporal check fails.
    let mut expired = ApprovalGrantV2::issue_one_shot(
        keyring,
        subject.clone(),
        IssuerAuthority::HumanReview,
        op,
        RiskLevel::Medium,
    )
    .unwrap();
    expired.not_before = Utc::now() - chrono::Duration::seconds(120);
    expired.expires_at = Utc::now() - chrono::Duration::seconds(60);
    sign_grant(keyring, &mut expired).unwrap();
    let expired_grant = ApprovalGrant::from_verified_v2("file_write", "test", expired)
        .with_caller_principal_id(Some("telegram:alice".to_string()));
    let denied = gate
        .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&expired_grant))
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));

    // Revoked: valid window and signature, but revoked_at is set.
    let mut revoked =
        ApprovalGrantV2::issue_one_shot(keyring, subject, IssuerAuthority::HumanReview, op, RiskLevel::Medium).unwrap();
    revoked.revoke("operator", Utc::now());
    sign_grant(keyring, &mut revoked).unwrap();
    let revoked_grant = ApprovalGrant::from_verified_v2("file_write", "test", revoked)
        .with_caller_principal_id(Some("telegram:alice".to_string()));
    let denied = gate
        .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&revoked_grant))
        .unwrap_err();
    assert!(denied.contains("runtime approval grant"));
}

// ── Audit compliance (EU AI Act Art.12) ──────────────────

/// Supervised policy rooted at a real temp workspace so the best-effort
/// audit hook actually writes `audit.log` (it skips `.`/empty workspaces).
fn audited_policy() -> (tempfile::TempDir, SecurityPolicy) {
    let tmp = tempfile::TempDir::new().expect("test: temp workspace");
    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        workspace_dir: tmp.path().to_path_buf(),
        ..SecurityPolicy::default()
    };
    (tmp, policy)
}

fn read_audit_events(workspace: &std::path::Path) -> Vec<crate::security::audit::AuditEvent> {
    let raw = std::fs::read_to_string(workspace.join("audit.log")).expect("test: read audit.log");
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("test: parse audit event"))
        .collect()
}

fn last_deny_reason(workspace: &std::path::Path) -> String {
    read_audit_events(workspace)
        .last()
        .and_then(|e| e.result.as_ref())
        .and_then(|r| r.error.clone())
        .expect("test: deny reason recorded")
}

#[test]
fn gate_with_audit_enabled_writes_audit_log() {
    let tmp = tempfile::TempDir::new().expect("test: temp workspace");
    let policy = SecurityPolicy {
        autonomy: AutonomyLevel::Supervised,
        workspace_dir: tmp.path().to_path_buf(),
        ..SecurityPolicy::default()
    }
    .with_audit_config(crate::config::AuditConfig::default());

    let gate = SideEffectGate::new(&policy);
    let _ = gate.authorize_resource_operation("file_write", "file_write:write:x", ResourceRiskLevel::Medium, None);

    assert!(
        tmp.path().join("audit.log").exists(),
        "audit.log must be created when security.audit.enabled=true"
    );
}

#[test]
fn forbidden_redirection_gate_records_one_deny_for_each_shell_entry_name_and_bypass() {
    let (tmp, policy) = audited_policy();
    let gate = SideEffectGate::new(&policy);
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        for command in ["cat </etc/passwd", "cat</etc/passwd"] {
            let reason = gate
                .authorize_command_execution(tool_name, command, None)
                .expect_err("forbidden redirection path should be denied");
            assert_eq!(reason, "forbidden path argument: /etc/passwd");
        }
    }

    let events = read_audit_events(tmp.path());
    assert_eq!(events.len(), 6, "each gate call must emit exactly one audit event");
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        let prefix = format!("{tool_name}:");
        let matching = events
            .iter()
            .filter(|event| {
                event
                    .action
                    .as_ref()
                    .and_then(|action| action.command.as_deref())
                    .is_some_and(|command| command.starts_with(&prefix))
            })
            .count();
        assert_eq!(matching, 2, "expected one audit decision per bypass for {tool_name}");
    }
}

#[test]
fn dynamic_path_gate_records_one_deny_for_each_shell_entry_name() {
    let (tmp, policy) = audited_policy();
    let gate = SideEffectGate::new(&policy);
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        let reason = gate
            .authorize_command_execution(tool_name, "FILE=/etc/passwd; eval 'cat $FILE'", None)
            .expect_err("wrapper-hidden dynamic shell path should fail closed");
        assert_eq!(reason, "forbidden dynamic path argument: $FILE");
    }

    let events = read_audit_events(tmp.path());
    assert_eq!(events.len(), 3, "each gate call must emit exactly one audit event");
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        let prefix = format!("{tool_name}:");
        let matching = events
            .iter()
            .filter(|event| {
                event
                    .action
                    .as_ref()
                    .and_then(|action| action.command.as_deref())
                    .is_some_and(|command| command.starts_with(&prefix))
            })
            .count();
        assert_eq!(matching, 1, "expected one dynamic-path audit decision for {tool_name}");
    }
}

#[test]
fn active_substitution_gate_records_one_deny_per_tool_and_form() {
    let (tmp, policy) = audited_policy();
    let gate = SideEffectGate::new(&policy);
    let commands = [
        r#"cat `printf '\057etc\057passwd'`"#,
        r#"echo "$(cat /etc/passwd)""#,
        "cat <(printf secret)",
    ];
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        for command in commands {
            let reason = gate
                .authorize_command_execution(tool_name, command, None)
                .expect_err("active substitution must fail closed");
            assert_eq!(reason, "forbidden active shell substitution");
        }
    }

    let events = read_audit_events(tmp.path());
    assert_eq!(events.len(), 9, "each gate call must emit exactly one audit event");
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        let prefix = format!("{tool_name}:");
        let matching = events
            .iter()
            .filter(|event| {
                event
                    .action
                    .as_ref()
                    .and_then(|action| action.command.as_deref())
                    .is_some_and(|command| command.starts_with(&prefix))
            })
            .count();
        assert_eq!(matching, 3, "expected one audit decision per substitution form");
    }
}

#[test]
fn line_continuation_substitution_gate_records_original_command_once_per_tool_and_form() {
    let (tmp, policy) = audited_policy();
    let gate = SideEffectGate::new(&policy);
    let commands = [
        "echo $\\\n(printf secret)",
        "cat <\\\n(printf secret)",
        "echo $\\\r\n(printf secret)",
        "cat <\\\r\n(printf secret)",
    ];
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        for command in commands {
            let reason = gate
                .authorize_command_execution(tool_name, command, None)
                .expect_err("line continuation must not split an active substitution operator");
            assert_eq!(reason, "forbidden active shell substitution");
        }
    }

    let events = read_audit_events(tmp.path());
    assert_eq!(events.len(), 12, "each gate call must emit exactly one audit event");
    for tool_name in ["shell", "cron_scheduler", "xin_runner"] {
        for command in commands {
            let expected = format!("{tool_name}:{command}");
            let matching = events
                .iter()
                .filter(|event| {
                    event.action.as_ref().and_then(|action| action.command.as_deref()) == Some(expected.as_str())
                })
                .count();
            assert_eq!(matching, 1, "audit must retain the original physical command exactly");
        }
    }
}

#[test]
fn gate_allow_writes_audit_event_with_compliance_fields() {
    use crate::acl::approval_grant::{ApprovalGrantV2, IssuerAuthority, RiskLevel, Subject, WitnessKeyring};
    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().expect("test: keyring");
    let op = "file_write:write:allowme";
    let grant_v2 = ApprovalGrantV2::issue_one_shot(
        keyring,
        Subject {
            agent_id: "prx:agent".to_string(),
            principal_id: "telegram:alice".to_string(),
            owner_id: "owner:alice".to_string(),
            workspace_id: "ws".to_string(),
            session_key: Some("s1".to_string()),
        },
        IssuerAuthority::HumanReview,
        op,
        RiskLevel::Medium,
    )
    .expect("test: issue grant");
    let grant_id = grant_v2.grant_id.clone();
    let grant = ApprovalGrant::from_verified_v2("file_write", "test", grant_v2)
        .with_caller_principal_id(Some("telegram:alice".to_string()));

    let (tmp, policy) = audited_policy();
    let gate = SideEffectGate::new(&policy);
    assert_eq!(
        gate.authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .expect("test: allow"),
        ResourceRiskLevel::Medium
    );

    let events = read_audit_events(tmp.path());
    let event = events.last().expect("an audit event was written");
    let actor = event.actor.as_ref().expect("actor present");
    assert_eq!(
        actor.user_id.as_deref(),
        Some("telegram:alice"),
        "subject principal recorded"
    );
    let action = event.action.as_ref().expect("action present");
    assert!(action.allowed, "decision is allow");
    let command = action.command.as_deref().expect("op recorded");
    assert!(command.contains(op), "op_id recorded");
    assert!(command.contains(&format!("grant_id={grant_id}")), "grant_id recorded");
    assert!(event.timestamp <= Utc::now(), "timestamp stamped");
}

#[test]
fn gate_deny_writes_audit_event_with_precise_reason() {
    use crate::acl::approval_grant::{
        ApprovalGrantV2, IssuerAuthority, RiskLevel, Subject, WitnessKeyring, sign_grant,
    };
    let _guard = global_keyring_guard();
    let keyring = WitnessKeyring::global().expect("test: keyring");
    let op = "file_write:write:denyme";
    let subject = Subject {
        agent_id: "prx:agent".to_string(),
        principal_id: "telegram:alice".to_string(),
        owner_id: "owner:alice".to_string(),
        workspace_id: "ws".to_string(),
        session_key: Some("s1".to_string()),
    };

    // (2) operation_hash=None (no precise binding, v1 wildcard grant)
    {
        let (tmp, policy) = audited_policy();
        let gate = SideEffectGate::new(&policy);
        let wildcard = ApprovalGrant::for_tool("file_write", "test", None);
        let _ = gate
            .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&wildcard))
            .unwrap_err();
        assert!(last_deny_reason(tmp.path()).contains("operation_hash=None"));
    }
    // (3) cross-tenant principal mismatch
    {
        let g = ApprovalGrantV2::issue_one_shot(
            keyring,
            subject.clone(),
            IssuerAuthority::HumanReview,
            op,
            RiskLevel::Medium,
        )
        .expect("test: issue");
        let grant = ApprovalGrant::from_verified_v2("file_write", "test", g)
            .with_caller_principal_id(Some("telegram:mallory".to_string()));
        let (tmp, policy) = audited_policy();
        let gate = SideEffectGate::new(&policy);
        let _ = gate
            .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .unwrap_err();
        assert!(last_deny_reason(tmp.path()).contains("principal mismatch"));
    }
    // (4) expired
    {
        let mut g = ApprovalGrantV2::issue_one_shot(
            keyring,
            subject.clone(),
            IssuerAuthority::HumanReview,
            op,
            RiskLevel::Medium,
        )
        .expect("test: issue");
        g.not_before = Utc::now() - chrono::Duration::seconds(120);
        g.expires_at = Utc::now() - chrono::Duration::seconds(60);
        sign_grant(keyring, &mut g).expect("test: sign");
        let grant = ApprovalGrant::from_verified_v2("file_write", "test", g)
            .with_caller_principal_id(Some("telegram:alice".to_string()));
        let (tmp, policy) = audited_policy();
        let gate = SideEffectGate::new(&policy);
        let _ = gate
            .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .unwrap_err();
        assert!(last_deny_reason(tmp.path()).contains("validity window"));
    }
    // (5) revoked
    {
        let mut g = ApprovalGrantV2::issue_one_shot(
            keyring,
            subject.clone(),
            IssuerAuthority::HumanReview,
            op,
            RiskLevel::Medium,
        )
        .expect("test: issue");
        g.revoke("operator", Utc::now());
        sign_grant(keyring, &mut g).expect("test: sign");
        let grant = ApprovalGrant::from_verified_v2("file_write", "test", g)
            .with_caller_principal_id(Some("telegram:alice".to_string()));
        let (tmp, policy) = audited_policy();
        let gate = SideEffectGate::new(&policy);
        let _ = gate
            .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .unwrap_err();
        assert!(last_deny_reason(tmp.path()).contains("revoked"));
    }
    // (6) single-use exhausted
    {
        let mut g =
            ApprovalGrantV2::issue_one_shot(keyring, subject, IssuerAuthority::HumanReview, op, RiskLevel::Medium)
                .expect("test: issue");
        g.uses_consumed = g.max_uses;
        sign_grant(keyring, &mut g).expect("test: sign");
        let grant = ApprovalGrant::from_verified_v2("file_write", "test", g)
            .with_caller_principal_id(Some("telegram:alice".to_string()));
        let (tmp, policy) = audited_policy();
        let gate = SideEffectGate::new(&policy);
        let _ = gate
            .authorize_resource_operation("file_write", op, ResourceRiskLevel::Medium, Some(&grant))
            .unwrap_err();
        assert!(last_deny_reason(tmp.path()).contains("no remaining uses"));
    }
}

// Phase 1: the per-command allowlist (`allowed_commands`) was removed, so the
// former `custom_allowlist` test (which asserted only listed base commands
// pass) no longer has a feature to exercise and was deleted.

// ── is_path_allowed ─────────────────────────────────────

// ── from_config ─────────────────────────────────────────

// ── Outbound recipient authorization (plan a1) ──────────────────────

fn outbound_rule(channel: Option<&str>, send_allow: &[&str], send_deny: &[&str]) -> crate::config::ScopeRule {
    crate::config::ScopeRule {
        user: None,
        channel: channel.map(str::to_string),
        chat_type: None,
        tools_allow: vec![],
        tools_deny: vec![],
        send_allow: send_allow.iter().map(|s| (*s).to_string()).collect(),
        send_deny: send_deny.iter().map(|s| (*s).to_string()).collect(),
        assign_allow: vec![],
        assign_deny: vec![],
    }
}

// ── R1: derivable recipient aliases ─────────────────────────────────

// ── Chat-assignment authorization (plan c1) ─────────────────────────

fn assign_rule(channel: Option<&str>, assign_allow: &[&str], assign_deny: &[&str]) -> crate::config::ScopeRule {
    crate::config::ScopeRule {
        channel: channel.map(str::to_string),
        assign_allow: assign_allow.iter().map(|entry| (*entry).to_string()).collect(),
        assign_deny: assign_deny.iter().map(|entry| (*entry).to_string()).collect(),
        ..crate::config::ScopeRule::default()
    }
}

fn assign_policy(rules: Vec<crate::config::ScopeRule>, owners: &[&str]) -> SecurityPolicy {
    SecurityPolicy {
        scope_rules: rules,
        assign_owners: owners.iter().map(|entry| (*entry).to_string()).collect(),
        ..SecurityPolicy::default()
    }
}

// ── Default policy ──────────────────────────────────────

// ── Edge cases: command injection ────────────────────────

// ── Edge cases: path traversal ──────────────────────────

// ── Edge cases: autonomy + command combos ────────────────

// ── is_tool_allowed / scope rules ────────────────────────

fn make_scope_policy(rules: Vec<crate::config::ScopeRule>, default_allow: bool) -> SecurityPolicy {
    SecurityPolicy {
        scope_rules: rules,
        scope_default_allow: default_allow,
        ..SecurityPolicy::default()
    }
}

// ══════════════════════════════════════════════════════════
// SECURITY CHECKLIST TESTS
// Checklist: gateway not public, pairing required,
//            filesystem scoped (no /), access via tunnel
// ══════════════════════════════════════════════════════════

// ── Checklist #3: Filesystem scoped (no /) ──────────────

// ── §1.2 Path resolution / symlink bypass tests ──────────

// ── Platform / cross-OS path handling ───────────────────────

mod gate_and_commands;

mod assign_rules;
