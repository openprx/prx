//! Native tools for inspecting persistent browser live-view sessions and
//! requesting human takeover for login, 2FA, checkout, or human verification.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::browser_live::{BrowserControlState, BrowserLiveHub};
use anyhow::Context;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Duration;

pub const BROWSER_SESSION_STATUS_TOOL_NAME: &str = "browser_session_status";
pub const BROWSER_REQUEST_TAKEOVER_TOOL_NAME: &str = "browser_request_takeover";

const DEFAULT_TAKEOVER_TIMEOUT_SECS: u64 = 300;
const MIN_TAKEOVER_TIMEOUT_SECS: u64 = 5;
const MAX_TAKEOVER_TIMEOUT_SECS: u64 = 1800;

fn tool_error(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message.into()),
    }
}

/// Built-in read-only tool reporting active persistent browser live-view sessions.
#[derive(Debug, Default, Clone, Copy)]
pub struct BrowserSessionStatusTool;

impl BrowserSessionStatusTool {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for BrowserSessionStatusTool {
    fn name(&self) -> &str {
        BROWSER_SESSION_STATUS_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Inspect active persistent browser live-view sessions, their control state \
         (ai_control, takeover_requested, human_control, closed), current URL, title, \
         viewport, and connected viewer count. Strictly passive and read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {},
            "required": []
        })
    }

    async fn execute(&self, _args: Value) -> anyhow::Result<ToolResult> {
        let sessions = BrowserLiveHub::shared().list_sessions();
        let payload = json!({
            "sessions": sessions,
            "count": sessions.len(),
        });
        let output = serde_json::to_string_pretty(&payload).context("serialize browser session status")?;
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
        &[ToolCategory::WebBrowsing]
    }
}

/// Built-in tool that hands a persistent browser session to the human operator
/// in the visible Web Console live view for login, 2FA, checkout, or human
/// verification, and optionally waits until the human releases control.
#[derive(Debug, Default, Clone, Copy)]
pub struct BrowserRequestTakeoverTool;

impl BrowserRequestTakeoverTool {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for BrowserRequestTakeoverTool {
    fn name(&self) -> &str {
        BROWSER_REQUEST_TAKEOVER_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Pause automation and hand a persistent live browser session to the human operator \
         in the visible Web Console UI for human-operated login, 2FA, checkout, or interactive \
         verification. Never attempts automated verification bypass; optionally waits until the \
         human clicks Release Control."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "reason": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Human-readable explanation of what needs manual action (e.g. login, 2FA, checkout, or verification)."
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional browser session ID. Defaults to the most recently active open session or creates a default persistent session."
                },
                "url": {
                    "type": "string",
                    "description": "Optional http://, https://, or about:blank URL to open before human takeover."
                },
                "wait_for_release": {
                    "type": "boolean",
                    "default": true,
                    "description": "When true (default), wait until the human releases control back to the agent or timeout_secs elapses."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": MIN_TAKEOVER_TIMEOUT_SECS,
                    "maximum": MAX_TAKEOVER_TIMEOUT_SECS,
                    "default": DEFAULT_TAKEOVER_TIMEOUT_SECS,
                    "description": "Maximum seconds to wait for human release when wait_for_release is true (default 300, clamped 5..=1800)."
                }
            },
            "required": ["reason"]
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(obj) = args.as_object() else {
            return Ok(tool_error("`browser_request_takeover` arguments must be a JSON object"));
        };
        let Some(reason) = obj
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return Ok(tool_error(
                "`browser_request_takeover` requires a non-empty `reason` string",
            ));
        };

        let session_id = match obj.get("session_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            Some(_) => return Ok(tool_error("`session_id` must be a string")),
        };

        let url = match obj.get("url") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            Some(_) => return Ok(tool_error("`url` must be a string")),
        };

        let wait_for_release = match obj.get("wait_for_release") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Ok(tool_error("`wait_for_release` must be a boolean")),
        };

        let timeout_secs = match obj.get("timeout_secs") {
            None | Some(Value::Null) => DEFAULT_TAKEOVER_TIMEOUT_SECS,
            Some(Value::Number(num)) => {
                let Some(raw) = num.as_u64() else {
                    return Ok(tool_error("`timeout_secs` must be a positive integer"));
                };
                raw.clamp(MIN_TAKEOVER_TIMEOUT_SECS, MAX_TAKEOVER_TIMEOUT_SECS)
            }
            Some(_) => return Ok(tool_error("`timeout_secs` must be an integer")),
        };

        let hub = BrowserLiveHub::shared();
        let (summary, release_notify) = match hub
            .request_takeover(session_id.as_deref(), reason.clone(), url.as_deref())
            .await
        {
            Ok(pair) => pair,
            Err(err) => return Ok(tool_error(err.to_string())),
        };

        let active_id = summary.id.clone();
        let takeover_path = format!("/api/browser/sessions/{active_id}/takeover");

        if !wait_for_release {
            let payload = json!({
                "ok": true,
                "status": "takeover_requested",
                "session_id": active_id,
                "current_url": summary.url,
                "reason": reason,
                "takeover_path": takeover_path,
            });
            let output = serde_json::to_string(&payload).context("serialize browser takeover result")?;
            return Ok(ToolResult {
                success: true,
                output,
                error: None,
            });
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        let mut last_url = summary.url;
        let final_status = loop {
            let notified = release_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            match hub.get_session(&active_id) {
                Ok(current) => {
                    last_url = current.url;
                    match current.state {
                        BrowserControlState::AiControl => break "released_by_human",
                        BrowserControlState::Closed => break "session_closed",
                        BrowserControlState::TakeoverRequested | BrowserControlState::HumanControl => {}
                    }
                }
                Err(_) => break "session_closed",
            }

            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                if let Ok(current) = hub.get_session(&active_id) {
                    last_url = current.url;
                    if current.state == BrowserControlState::AiControl {
                        break "released_by_human";
                    }
                }
                break "timed_out";
            }
        };

        let payload = json!({
            "ok": true,
            "status": final_status,
            "session_id": active_id,
            "current_url": last_url,
            "reason": reason,
            "takeover_path": takeover_path,
        });
        let output = serde_json::to_string(&payload).context("serialize browser takeover result")?;
        Ok(ToolResult {
            success: true,
            output,
            error: None,
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::WebBrowsing]
    }
}
