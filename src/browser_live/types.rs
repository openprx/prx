//! Shared protocol, state, and validation types for native persistent browser
//! live-view sessions.

use serde::{Deserialize, Serialize};

/// Default browser viewport width in CSS pixels.
pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
/// Default browser viewport height in CSS pixels.
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;

const MIN_VIEWPORT_WIDTH: u32 = 320;
const MAX_VIEWPORT_WIDTH: u32 = 3840;
const MIN_VIEWPORT_HEIGHT: u32 = 240;
const MAX_VIEWPORT_HEIGHT: u32 = 2160;
const MAX_PROFILE_NAME_LEN: usize = 64;

/// Control ownership state of a live browser session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserControlState {
    AiControl,
    TakeoverRequested,
    HumanControl,
    Closed,
}

/// Public snapshot of a live browser session returned by REST, WS, and tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSessionSummary {
    pub id: String,
    pub profile: String,
    pub state: BrowserControlState,
    pub reason: Option<String>,
    pub url: String,
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub viewer_count: usize,
    pub created_at: String,
    pub updated_at: String,
    pub requested_at: Option<String>,
    pub external_cdp: bool,
    pub recording: bool,
    pub recorded_steps: usize,
}

/// DOM element metadata captured via CDP during Teach-a-Task recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedElement {
    pub tag: String,
    pub selector: Option<String>,
    pub label: Option<String>,
    pub input_type: Option<String>,
    pub is_sensitive: bool,
}

/// Action kind captured during Teach-a-Task browser recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedActionKind {
    Navigate,
    Click,
    Type,
    PressKey,
    Scroll,
    Back,
    Forward,
    Reload,
}

/// Single recorded browser action step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedAction {
    pub seq: usize,
    pub timestamp: String,
    pub kind: RecordedActionKind,
    pub url: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub redacted: bool,
    pub element: Option<RecordedElement>,
    pub summary: String,
}

/// Snapshot of a session's Teach-a-Task recording state and synthesized draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSnapshot {
    pub session_id: String,
    pub recording: bool,
    pub started_at: Option<String>,
    pub stopped_at: Option<String>,
    pub start_url: Option<String>,
    pub steps: Vec<RecordedAction>,
    pub draft_markdown: String,
}

/// Request payload for `POST /api/browser/sessions/{id}/record/save`.
#[derive(Debug, Clone, Deserialize)]
pub struct SaveSkillRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub markdown: Option<String>,
    pub overwrite: Option<bool>,
}

/// Response payload for `POST /api/browser/sessions/{id}/record/save`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSkillResponse {
    pub saved: bool,
    pub name: String,
    pub path: String,
    pub markdown: String,
}

/// Request payload for `POST /api/browser/sessions`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreateBrowserSessionRequest {
    pub profile: Option<String>,
    pub start_url: Option<String>,
    pub cdp_url: Option<String>,
    pub viewport_width: Option<u32>,
    pub viewport_height: Option<u32>,
    pub headed: Option<bool>,
}

/// Navigation history/reload action for `POST /api/browser/sessions/{id}/navigate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigateAction {
    Back,
    Forward,
    Reload,
}

/// Request payload for `POST /api/browser/sessions/{id}/navigate`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NavigateBrowserRequest {
    pub url: Option<String>,
    pub action: Option<NavigateAction>,
}

/// Server-to-client WebSocket messages streamed over `/api/browser/sessions/{id}/ws`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserWsServerEvent {
    State {
        session: BrowserSessionSummary,
    },
    Frame {
        data: String,
        width: u32,
        height: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Notice {
        message: String,
    },
    Error {
        message: String,
    },
}

/// Client-to-server WebSocket commands sent over `/api/browser/sessions/{id}/ws`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserWsClientCommand {
    Mouse {
        event: String,
        x: f64,
        y: f64,
        button: Option<String>,
        click_count: Option<u32>,
        delta_x: Option<f64>,
        delta_y: Option<f64>,
    },
    Key {
        event: String,
        key: String,
        code: Option<String>,
        text: Option<String>,
        modifiers: Option<u32>,
    },
    Navigate {
        url: String,
    },
    Reload,
    Back,
    Forward,
    Takeover,
    Release,
}

/// Typed domain errors for browser live-view operations.
#[derive(Debug, thiserror::Error)]
pub enum BrowserLiveError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("browser session `{0}` not found")]
    NotFound(String),
    #[error("browser session `{0}` is closed")]
    Closed(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    LaunchFailed(String),
    #[error("{0}")]
    CdpFailed(String),
    #[error("{0}")]
    StorageFailed(String),
}

/// Validate and normalize a browser profile name.
///
/// Defaults to `"default"` when omitted. Only `[a-zA-Z0-9_-]` (1..=64 chars) is
/// accepted to prevent path traversal into parent directories.
pub fn sanitize_profile_name(raw: Option<&str>) -> Result<String, BrowserLiveError> {
    let Some(value) = raw else {
        return Ok("default".to_owned());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROFILE_NAME_LEN {
        return Err(BrowserLiveError::InvalidInput(format!(
            "profile name must be 1..={MAX_PROFILE_NAME_LEN} characters of [a-zA-Z0-9_-]"
        )));
    }
    if !trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(BrowserLiveError::InvalidInput(
            "profile name may only contain ASCII letters, digits, '_' and '-'".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a browser navigation URL.
///
/// Only `http://`, `https://`, and `about:blank` are allowed; local-file and
/// script schemes (`file://`, `javascript:`, `chrome://`, `data:`, etc.) are
/// rejected.
pub fn validate_navigation_url(raw: &str) -> Result<String, BrowserLiveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BrowserLiveError::InvalidInput("URL must not be empty".to_owned()));
    }
    if trimmed.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(BrowserLiveError::InvalidInput(
            "URL must not contain whitespace or control characters".to_owned(),
        ));
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://"));
    let Some(after_scheme) = rest else {
        return Err(BrowserLiveError::InvalidInput(
            "only http://, https://, and about:blank URLs are allowed".to_owned(),
        ));
    };
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(BrowserLiveError::InvalidInput(
            "URL must include a non-empty host".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Clamp requested viewport dimensions into safe Chromium bounds.
pub fn clamp_viewport(width: Option<u32>, height: Option<u32>) -> (u32, u32) {
    let w = width
        .unwrap_or(DEFAULT_VIEWPORT_WIDTH)
        .clamp(MIN_VIEWPORT_WIDTH, MAX_VIEWPORT_WIDTH);
    let h = height
        .unwrap_or(DEFAULT_VIEWPORT_HEIGHT)
        .clamp(MIN_VIEWPORT_HEIGHT, MAX_VIEWPORT_HEIGHT);
    (w, h)
}
