//! Structured JSONL audit event schema and builder helpers.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Category of security-relevant operation recorded in an [`AuditEvent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventType {
    CommandExecution,
    FileAccess,
    ConfigChange,
    AuthSuccess,
    AuthFailure,
    PolicyViolation,
    SecurityEvent,
    ToolGate,
}

/// Subject attribution for an [`AuditEvent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Actor {
    pub channel: String,
    pub user_id: Option<String>,
    pub username: Option<String>,
}

/// Operation payload and authorization verdict attached to an [`AuditEvent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub command: Option<String>,
    pub risk_level: Option<String>,
    pub approved: bool,
    pub allowed: bool,
}

/// Completion outcome and timing details for an audited operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
}

/// Policy-enforcement metadata carried alongside every [`AuditEvent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityContext {
    pub policy_violation: bool,
    pub rate_limit_remaining: Option<u32>,
}

/// Single JSONL record written to the workspace audit log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub event_id: String,
    pub event_type: AuditEventType,
    pub actor: Option<Actor>,
    pub action: Option<Action>,
    pub result: Option<ExecutionResult>,
    pub security: SecurityContext,
}

impl AuditEvent {
    /// Mint a fresh [`AuditEvent`] stamped with the current UTC clock and a random UUID v4.
    pub fn new(event_type: AuditEventType) -> Self {
        Self {
            timestamp: Utc::now(),
            event_id: Uuid::new_v4().to_string(),
            event_type,
            actor: None,
            action: None,
            result: None,
            security: SecurityContext {
                policy_violation: false,
                rate_limit_remaining: None,
            },
        }
    }

    /// Attach subject identity metadata.
    pub fn with_actor(mut self, channel: String, user_id: Option<String>, username: Option<String>) -> Self {
        self.actor = Some(Actor {
            channel,
            user_id,
            username,
        });
        self
    }

    /// Attach action command, risk tier, and authorization flags.
    pub fn with_action(mut self, command: String, risk_level: String, approved: bool, allowed: bool) -> Self {
        self.action = Some(Action {
            command: Some(command),
            risk_level: Some(risk_level),
            approved,
            allowed,
        });
        self
    }

    /// Attach completion status, optional exit code, duration, and error summary.
    pub fn with_result(
        mut self,
        success: bool,
        exit_code: Option<i32>,
        duration_ms: u64,
        error: Option<String>,
    ) -> Self {
        self.result = Some(ExecutionResult {
            success,
            exit_code,
            duration_ms: Some(duration_ms),
            error,
        });
        self
    }
}

/// Borrowed descriptor for auditing a shell command run.
#[derive(Debug, Clone)]
pub struct CommandExecutionLog<'a> {
    pub channel: &'a str,
    pub command: &'a str,
    pub risk_level: &'a str,
    pub approved: bool,
    pub allowed: bool,
    pub success: bool,
    pub duration_ms: u64,
}

/// Borrowed descriptor for auditing a [`crate::security::SideEffectGate`] authorization verdict
/// with EU AI Act Art. 12 traceability fields (`principal_id`, `grant_id`, operation, and reason).
#[derive(Debug, Clone)]
pub struct SideEffectDecisionLog<'a> {
    pub tool_name: &'a str,
    pub operation_name: &'a str,
    pub risk_level: &'a str,
    pub approved: bool,
    pub allowed: bool,
    pub error: Option<&'a str>,
    pub principal_id: Option<&'a str>,
    pub grant_id: Option<&'a str>,
}
