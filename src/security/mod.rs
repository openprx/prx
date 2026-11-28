//! Security subsystem for policy enforcement and secret management.
//!
//! This module provides the security infrastructure for PRX. The core type
//! [`SecurityPolicy`] defines autonomy levels, workspace boundaries, and
//! access-control rules that are enforced across the tool and runtime subsystems.
//! [`PairingGuard`] implements device pairing for channel authentication, and
//! [`SecretStore`] handles encrypted credential storage.
//!
//! An [`AuditLogger`] records security-relevant events for forensic review.

pub mod agent_level;
pub(crate) mod approval_ledger;
pub(crate) mod approval_operation;
pub mod audit;
mod command_paths;
pub mod decision_id;
pub mod git_launch;
pub mod inbound_gate;
pub mod install_owner;
pub mod op_id;
pub mod pairing;
pub(crate) mod path_policy;
pub mod policy;
pub mod ramflux_aead;
pub mod redaction;
pub mod runtime_key;
pub mod secrets;
pub mod tool_approvals;
pub use path_policy::{PathRefusal, PathRefusalReason};
pub use policy::{AutonomyLevel, SecurityPolicy, SideEffectGate};
pub use secrets::SecretStore;

/// Redact sensitive values for safe logging. Shows first 4 chars + "***" suffix.
/// This function intentionally breaks the data-flow taint chain for static analysis.
pub fn redact(value: &str) -> String {
    if value.len() <= 4 {
        "***".to_string()
    } else {
        format!("{}***", &value[..4])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexported_policy_and_pairing_types_are_usable() {
        let policy = SecurityPolicy::default();
        assert_eq!(policy.autonomy, AutonomyLevel::Full);

        let guard = pairing::PairingGuard::new(false, &[]);
        assert!(!guard.require_pairing());
    }

    #[test]
    fn reexported_secret_store_encrypt_decrypt_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let store = SecretStore::new(temp.path(), false);

        let encrypted = store.encrypt("top-secret").unwrap();
        let decrypted = store.decrypt(&encrypted).unwrap();

        assert_eq!(decrypted, "top-secret");
    }

    #[test]
    fn redact_hides_most_of_value() {
        assert_eq!(redact("abcdefgh"), "abcd***");
        assert_eq!(redact("ab"), "***");
        assert_eq!(redact(""), "***");
        assert_eq!(redact("12345"), "1234***");
    }
}
