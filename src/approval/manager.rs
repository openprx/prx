//! Session-local approval cache and decision audit ledger for supervised turns.

use super::prompt::{format_argument_preview, read_terminal_verdict};
use super::types::{ApprovalLogEntry, ApprovalRequest, ApprovalResponse};
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashSet;

const SESSION_SHORTCUT_LIMIT: usize = 100;

/// Session-scoped UI and audit state consulted only when `SecurityPolicy::decide` yields `Ask`.
///
/// Under `Full` autonomy (the PRX default), policy admission never routes here.
pub struct ApprovalManager {
    remembered_tools: Mutex<HashSet<String>>,
    recorded_entries: Mutex<Vec<ApprovalLogEntry>>,
}

impl ApprovalManager {
    /// Construct an empty session approval cache and audit trail.
    #[must_use]
    pub fn new() -> Self {
        Self {
            remembered_tools: Mutex::new(HashSet::new()),
            recorded_entries: Mutex::new(Vec::new()),
        }
    }

    /// Check whether `tool_id` has already received an `Always` verdict in this session.
    #[must_use]
    pub fn is_session_allowlisted(&self, tool_id: &str) -> bool {
        self.remembered_tools.lock().contains(tool_id)
    }

    /// Persist a resolved operator decision into the audit trail and update session shortcuts.
    pub fn record_decision(&self, tool_id: &str, payload: &Value, verdict: ApprovalResponse, surface: &str) {
        if verdict == ApprovalResponse::Always {
            let mut shortcuts = self.remembered_tools.lock();
            if shortcuts.contains(tool_id) || shortcuts.len() < SESSION_SHORTCUT_LIMIT {
                shortcuts.insert(tool_id.to_owned());
            } else {
                tracing::warn!(
                    tool = tool_id,
                    cap = SESSION_SHORTCUT_LIMIT,
                    "session approval cache reached capacity; keeping per-call confirmation"
                );
            }
        }

        let record = ApprovalLogEntry {
            timestamp: Utc::now().to_rfc3339(),
            tool_name: tool_id.to_owned(),
            arguments_summary: format_argument_preview(payload),
            decision: verdict,
            channel: surface.to_owned(),
        };
        self.recorded_entries.lock().push(record);
    }

    /// Return a cloned snapshot of all recorded approval audit entries.
    #[must_use]
    pub fn audit_log(&self) -> Vec<ApprovalLogEntry> {
        self.recorded_entries.lock().clone()
    }

    /// Return a cloned snapshot of tool names remembered via `Always` in this session.
    #[must_use]
    pub fn session_allowlist(&self) -> HashSet<String> {
        self.remembered_tools.lock().clone()
    }

    /// Run a synchronous CLI confirmation prompt on standard error/input.
    #[must_use]
    pub fn prompt_cli(&self, pending: &ApprovalRequest) -> ApprovalResponse {
        read_terminal_verdict(pending)
    }
}

impl Default for ApprovalManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::ApprovalRisk;

    #[test]
    fn always_verdict_populates_session_shortcut_while_yes_does_not() {
        let tracker = ApprovalManager::default();
        assert!(
            !tracker.is_session_allowlisted("file_write"),
            "fresh session must not pre-populate shortcuts"
        );

        tracker.record_decision("file_write", &serde_json::json!({}), ApprovalResponse::Yes, "cli");
        assert!(
            !tracker.is_session_allowlisted("file_write"),
            "one-shot Yes verdict must not persist across calls"
        );

        tracker.record_decision(
            "shell",
            &serde_json::json!({"command": "pwd"}),
            ApprovalResponse::Always,
            "cli",
        );
        assert!(
            tracker.is_session_allowlisted("shell"),
            "Always verdict must register tool in session set"
        );
        assert!(tracker.session_allowlist().contains("shell"));
    }

    #[test]
    fn audit_ledger_captures_verdicts_channels_and_rfc3339_timestamps() {
        let tracker = ApprovalManager::new();
        tracker.record_decision(
            "shell",
            &serde_json::json!({"command": "cargo check"}),
            ApprovalResponse::No,
            "cli",
        );
        tracker.record_decision(
            "file_write",
            &serde_json::json!({"path": "notes.md", "content": "ok"}),
            ApprovalResponse::Yes,
            "telegram",
        );

        let entries = tracker.audit_log();
        assert_eq!(entries.len(), 2, "both decisions must be appended in order");

        let first = entries.first().expect("test: first entry present");
        assert_eq!(first.tool_name, "shell");
        assert_eq!(first.decision, ApprovalResponse::No);
        assert_eq!(first.channel, "cli");
        assert!(!first.timestamp.is_empty(), "timestamp must be populated");

        let second = entries.get(1).expect("test: second entry present");
        assert_eq!(second.tool_name, "file_write");
        assert_eq!(second.decision, ApprovalResponse::Yes);
        assert_eq!(second.channel, "telegram");
    }

    #[test]
    fn argument_preview_handles_objects_scalars_and_multibyte_truncation() {
        let object_preview = format_argument_preview(&serde_json::json!({
            "command": "ls -la",
            "cwd": "workspace"
        }));
        assert!(object_preview.contains("command: ls -la"));
        assert!(object_preview.contains("cwd: workspace"));

        let long_ascii = "a".repeat(180);
        let clipped_ascii = format_argument_preview(&serde_json::json!({"body": long_ascii}));
        assert!(clipped_ascii.contains('…'));
        assert!(clipped_ascii.len() < 180);

        let long_utf8 = "🦀".repeat(110);
        let clipped_utf8 = format_argument_preview(&serde_json::json!({"emoji": long_utf8}));
        assert!(clipped_utf8.contains("emoji:"));
        assert!(clipped_utf8.contains('…'));

        let scalar_preview = format_argument_preview(&serde_json::json!("plain-scalar"));
        assert!(scalar_preview.contains("plain-scalar"));
    }

    #[test]
    fn request_and_response_types_round_trip_lowercase_json() {
        let encoded_always = serde_json::to_string(&ApprovalResponse::Always).expect("test: serialize Always");
        assert_eq!(encoded_always, "\"always\"");

        let decoded_no: ApprovalResponse = serde_json::from_str("\"no\"").expect("test: deserialize no");
        assert_eq!(decoded_no, ApprovalResponse::No);

        let mut req = ApprovalRequest::new("shell", serde_json::json!({"command": "true"}));
        req.risk = Some(ApprovalRisk::High);
        let wire = serde_json::to_string(&req).expect("test: serialize request");
        let restored: ApprovalRequest = serde_json::from_str(&wire).expect("test: deserialize request");
        assert_eq!(restored.tool_name, "shell");
        assert_eq!(restored.risk, Some(ApprovalRisk::High));
    }
}
