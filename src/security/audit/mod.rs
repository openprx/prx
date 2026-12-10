//! Workspace-confined JSONL security audit trail, side-effect gate traceability, and log rotation.

mod confinement;
mod event;
mod logger;

#[cfg(unix)]
pub(crate) use self::confinement::symlinked_log_directory;
pub use self::event::{
    Action, Actor, AuditEvent, AuditEventType, CommandExecutionLog, ExecutionResult, SecurityContext,
    SideEffectDecisionLog,
};
pub use self::logger::{AuditLogger, record_side_effect_decision_best_effort};
