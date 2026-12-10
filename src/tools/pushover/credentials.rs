//! Workspace `.env` credential loader and Pushover REST API request helper.

use crate::tools::traits::ToolResult;
use serde_json::{Value, json};
use std::path::Path;

const PUSHOVER_MESSAGES_ENDPOINT: &str = "https://api.pushover.net/1/messages.json";
const PUSHOVER_PROXY_SERVICE_ID: &str = "tool.pushover";
const PUSHOVER_TOTAL_TIMEOUT_SECS: u64 = 15;
const PUSHOVER_CONNECT_TIMEOUT_SECS: u64 = 10;

/// JSON parameter schema advertised for `pushover`.
pub(super) fn parameters_contract() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "message": {
                "type": "string",
                "minLength": 1,
                "description": "The notification message to send"
            },
            "title": {
                "type": "string",
                "description": "Optional notification title"
            },
            "priority": {
                "type": "integer",
                "minimum": -2,
                "maximum": 2,
                "description": "Message priority: -2 (lowest/silent), -1 (low/no sound), 0 (normal), 1 (high), 2 (emergency/repeating)"
            },
            "sound": {
                "type": "string",
                "description": "Notification sound override (e.g., 'pushover', 'bike', 'bugle', 'cashregister', etc.)"
            }
        },
        "required": ["message"]
    })
}

/// Validated Pushover notification payload ready for multipart transmission.
pub(super) struct NotificationPayload {
    pub(super) message: String,
    pub(super) title: Option<String>,
    pub(super) priority: Option<i64>,
    pub(super) sound: Option<String>,
}

/// Strip matching surrounding quotes and trailing inline ` #` comments from a `.env` value.
fn normalize_dotenv_value(raw_val: &str) -> String {
    let trimmed = raw_val.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')))
        .unwrap_or(trimmed);

    match unquoted.split_once(" #") {
        Some((before_comment, _)) => before_comment.trim().to_owned(),
        None => unquoted.trim().to_owned(),
    }
}

/// Read `(PUSHOVER_TOKEN, PUSHOVER_USER_KEY)` from `<workspace_root>/.env`.
pub(super) async fn read_workspace_credentials(workspace_root: &Path) -> anyhow::Result<(String, String)> {
    let dotenv_file = workspace_root.join(".env");
    let raw_text = tokio::fs::read_to_string(&dotenv_file)
        .await
        .map_err(|err| anyhow::anyhow!("Failed to read {}: {err}", dotenv_file.display()))?;

    let mut api_token: Option<String> = None;
    let mut recipient_key: Option<String> = None;

    for raw_line in raw_text.lines() {
        let entry = raw_line.trim();
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        let assignment = entry.strip_prefix("export ").map_or(entry, str::trim);
        let Some((raw_name, raw_val)) = assignment.split_once('=') else {
            continue;
        };
        let key_name = raw_name.trim();
        let parsed_val = normalize_dotenv_value(raw_val);
        if key_name.eq_ignore_ascii_case("PUSHOVER_TOKEN") {
            api_token = Some(parsed_val);
        } else if key_name.eq_ignore_ascii_case("PUSHOVER_USER_KEY") {
            recipient_key = Some(parsed_val);
        }
    }

    let token = api_token.ok_or_else(|| anyhow::anyhow!("PUSHOVER_TOKEN not found in .env"))?;
    let user = recipient_key.ok_or_else(|| anyhow::anyhow!("PUSHOVER_USER_KEY not found in .env"))?;
    Ok((token, user))
}

/// Transmit a validated notification to the Pushover REST endpoint.
pub(super) async fn send_pushover_message(
    api_token: String,
    recipient_key: String,
    payload: NotificationPayload,
) -> anyhow::Result<ToolResult> {
    let mut form = reqwest::multipart::Form::new()
        .text("token", api_token)
        .text("user", recipient_key)
        .text("message", payload.message);

    if let Some(heading) = payload.title {
        form = form.text("title", heading);
    }
    if let Some(level) = payload.priority {
        form = form.text("priority", level.to_string());
    }
    if let Some(tone) = payload.sound {
        form = form.text("sound", tone);
    }

    let http_client = crate::config::build_runtime_proxy_client_with_timeouts(
        PUSHOVER_PROXY_SERVICE_ID,
        PUSHOVER_TOTAL_TIMEOUT_SECS,
        PUSHOVER_CONNECT_TIMEOUT_SECS,
    )?;
    let http_response = http_client
        .post(PUSHOVER_MESSAGES_ENDPOINT)
        .multipart(form)
        .send()
        .await?;

    let status_code = http_response.status();
    let response_body = http_response.text().await.unwrap_or_default();

    if !status_code.is_success() {
        return Ok(ToolResult {
            success: false,
            output: response_body,
            error: Some(format!("Pushover API returned status {status_code}")),
        });
    }

    let app_status = serde_json::from_str::<Value>(&response_body)
        .ok()
        .and_then(|doc| doc.get("status").and_then(Value::as_i64));

    if app_status == Some(1) {
        Ok(ToolResult {
            success: true,
            output: format!("Pushover notification sent successfully. Response: {response_body}"),
            error: None,
        })
    } else {
        Ok(ToolResult {
            success: false,
            output: response_body,
            error: Some("Pushover API returned an application-level error".to_owned()),
        })
    }
}
