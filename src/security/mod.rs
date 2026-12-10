//! Security policy, encrypted credential storage, channel/gateway pairing, and confined audit trail.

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

pub use self::path_policy::{PathRefusal, PathRefusalReason};
pub use self::policy::{AutonomyLevel, SecurityPolicy, SideEffectGate};
pub use self::secrets::{SecretStore, mask_identifier as redact};
