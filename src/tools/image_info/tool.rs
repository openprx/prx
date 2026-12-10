//! `ImageInfoTool` implementation and workspace path confinement checks.

use super::header::{identify_image_format, media_type_for_format, parameters_contract, parse_pixel_dimensions};
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use base64::Engine as _;
use serde_json::Value;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

/// Upper bound on image file size read into memory (5 MiB).
const IMAGE_READ_CAP_BYTES: u64 = 5 * 1024 * 1024;

const TOOL_NAME: &str = "image_info";
const TOOL_DESCRIPTION: &str =
    "Read image file metadata (format, dimensions, size) and optionally return base64-encoded data.";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::Media];

/// Tool that inspects local image metadata and optionally emits a base64 data URI.
pub struct ImageInfoTool {
    policy: Arc<SecurityPolicy>,
}

impl ImageInfoTool {
    /// Construct an `ImageInfoTool` bound to `security`.
    #[must_use]
    pub const fn new(security: Arc<SecurityPolicy>) -> Self {
        Self { policy: security }
    }

    /// Detect the container format label (`"png"`, `"jpeg"`, `"gif"`, `"webp"`, `"bmp"`, or `"unknown"`).
    #[must_use]
    pub(crate) fn detect_format(bytes: &[u8]) -> &'static str {
        identify_image_format(bytes)
    }

    /// Extract `(width, height)` pixel dimensions from header bytes when supported.
    #[must_use]
    pub(crate) fn extract_dimensions(bytes: &[u8], format: &str) -> Option<(u32, u32)> {
        parse_pixel_dimensions(bytes, format)
    }

    fn call_runs_unrestricted(&self) -> bool {
        let effective = crate::tools::effective_autonomy::call_policy(&self.policy);
        effective.autonomy == AutonomyLevel::Full && !self.policy.evaluation_sandbox
    }

    async fn resolve_target_path(&self, requested: &str) -> Result<PathBuf, String> {
        let unrestricted = self.call_runs_unrestricted();
        if !unrestricted && !self.policy.is_path_allowed(requested) {
            return Err(format!("Path not allowed: {requested} (must be within workspace)"));
        }

        let candidate = if unrestricted {
            crate::security::path_policy::resolve_full_request_path(&self.policy.workspace_dir, requested)
                .map_err(|err| format!("File not found: {requested} ({err})"))?
        } else {
            self.policy.workspace_dir.join(requested)
        };

        let canonical = tokio::fs::canonicalize(&candidate)
            .await
            .map_err(|err| format!("File not found: {requested} ({err})"))?;

        if !unrestricted && !self.policy.is_resolved_path_allowed(&canonical) {
            return Err(format!("Resolved path escapes workspace: {}", canonical.display()));
        }

        Ok(canonical)
    }
}

const fn failed_result(reason: String) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(reason),
    }
}

fn render_image_summary(requested_path: &str, byte_count: u64, payload: &[u8], include_b64: bool) -> String {
    let format_label = identify_image_format(payload);
    let mut summary = format!("File: {requested_path}\nFormat: {format_label}\nSize: {byte_count} bytes");

    if let Some((width, height)) = parse_pixel_dimensions(payload, format_label) {
        let _ = write!(summary, "\nDimensions: {width}x{height}");
    }

    if include_b64 {
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let mime = media_type_for_format(format_label);
        let _ = write!(summary, "\ndata:{mime};base64,{encoded}");
    }

    summary
}

#[async_trait]
impl Tool for ImageInfoTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        parameters_contract()
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let requested_path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing 'path' parameter"))?;

        let include_b64 = args.get("include_base64").and_then(Value::as_bool).unwrap_or(false);

        let canonical = match self.resolve_target_path(requested_path).await {
            Ok(path) => path,
            Err(reason) => return Ok(failed_result(reason)),
        };

        let meta = tokio::fs::metadata(&canonical)
            .await
            .map_err(|err| anyhow::anyhow!("Failed to read file metadata: {err}"))?;
        let byte_count = meta.len();
        if byte_count > IMAGE_READ_CAP_BYTES {
            return Ok(failed_result(format!(
                "Image too large: {byte_count} bytes (max {IMAGE_READ_CAP_BYTES} bytes)"
            )));
        }

        let payload = tokio::fs::read(&canonical)
            .await
            .map_err(|err| anyhow::anyhow!("Failed to read image file: {err}"))?;

        Ok(ToolResult {
            success: true,
            output: render_image_summary(requested_path, byte_count, &payload, include_b64),
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
