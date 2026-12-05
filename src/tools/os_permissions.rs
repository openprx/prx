//! `os_permissions_status` — passive read-only cross-OS session and capability diagnostic tool.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use anyhow::Context;
use async_trait::async_trait;
use serde_json::json;

pub const OS_PERMISSIONS_STATUS_TOOL_NAME: &str = "os_permissions_status";

/// Built-in read-only tool reporting OS GUI session posture and permission status.
pub struct OsPermissionsStatusTool;

impl OsPermissionsStatusTool {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for OsPermissionsStatusTool {
    fn name(&self) -> &str {
        OS_PERMISSIONS_STATUS_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Inspect host OS GUI session readiness and system permission posture (macOS Aqua/TCC, \
         Linux Wayland/X11/Xvfb/linger, Windows interactive desktop/UAC/Developer Mode). \
         Strictly passive and read-only: never blocks execution or triggers OS consent dialogs."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {},
            "required": []
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let report = tokio::task::spawn_blocking(crate::platform::permissions::collect_os_permissions_report)
            .await
            .context("OS permissions probe worker failed")?;
        let output = serde_json::to_string_pretty(&report).context("serialize OS permissions report")?;
        Ok(ToolResult {
            success: true,
            output,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::System]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_and_schema_are_read_only_and_strict() {
        let tool = OsPermissionsStatusTool::new();
        assert_eq!(tool.name(), "os_permissions_status");
        assert!(!tool.description().is_empty(), "description must not be empty");
        let schema = tool.parameters_schema();
        assert_eq!(
            schema.get("additionalProperties"),
            Some(&json!(false)),
            "schema must reject unknown properties"
        );
        assert!(
            crate::security::policy::is_read_only_tool(tool.name()),
            "os_permissions_status must be registered in READ_ONLY_TOOLS"
        );
    }

    #[tokio::test]
    async fn execute_returns_valid_permissions_report_json() {
        let tool = OsPermissionsStatusTool::new();
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), tool.execute(json!({})))
            .await
            .expect("test: os_permissions_status timed out")
            .expect("test: os_permissions_status execution failed");
        assert!(result.success, "expected successful ToolResult");
        assert!(result.error.is_none(), "expected no error field");
        let parsed: serde_json::Value = serde_json::from_str(&result.output).expect("test: output must be valid JSON");
        assert!(parsed.get("os").and_then(serde_json::Value::as_str).is_some());
        assert!(parsed.get("arch").and_then(serde_json::Value::as_str).is_some());
        assert!(parsed.get("session_kind").and_then(serde_json::Value::as_str).is_some());
        assert!(parsed.get("gui_ready").and_then(serde_json::Value::as_bool).is_some());
        assert!(
            parsed
                .get("checks")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|checks| !checks.is_empty()),
            "checks array must be non-empty"
        );
    }
}
