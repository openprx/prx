//! Teach-a-Task browser action recorder, CDP DOM element inspection helpers,
//! automatic credential redaction, keystroke/scroll coalescing, and atomic
//! `SKILL.md` synthesis/activation.

use super::types::{
    BrowserLiveError, NavigateAction, RecordedAction, RecordedActionKind, RecordedElement, RecordingSnapshot,
    SaveSkillRequest, SaveSkillResponse,
};
use chrono::Utc;
use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

/// Maximum recorded steps retained per session before gracefully dropping overflow.
pub const MAX_RECORDED_STEPS: usize = 200;

/// Bounded timeout for passive CDP DOM element inspection so recording never
/// stalls real human clicks or typing.
pub const DOM_INSPECT_TIMEOUT: Duration = Duration::from_millis(500);

const SECRET_PLACEHOLDER: &str = "{{secret_input}}";
const DEFAULT_DRAFT_NAME: &str = "recorded-workflow";
const DEFAULT_DRAFT_DESCRIPTION: &str = "Automated browser workflow recorded via Live Browser";
const MAX_SKILL_NAME_LEN: usize = 64;
const MAX_DESCRIPTION_LEN: usize = 512;
const MAX_LABEL_LEN: usize = 64;
const MAX_SELECTOR_LEN: usize = 160;
const MAX_TYPED_TEXT_LEN: usize = 2048;
const MAX_SUMMARY_PREVIEW_LEN: usize = 48;
const MAX_SKILL_MARKDOWN_BYTES: usize = 256 * 1024;
const FRONTMATTER_WINDOW_BYTES: usize = 8 * 1024;

const INSPECT_ELEMENT_HELPER_JS: &str = r#"
function inspectElement(el) {
  if (!el || !el.tagName) return null;
  var tag = String(el.tagName).toLowerCase();
  var inputType = tag === 'input'
    ? String(el.getAttribute('type') || el.type || 'text').toLowerCase()
    : null;
  var autocomplete = String(el.getAttribute('autocomplete') || '').toLowerCase();
  var nameAttr = String(el.getAttribute('name') || '');
  var idAttr = String(el.id || '');
  var testId = String(el.getAttribute('data-testid') || '');
  var ariaLabel = String(el.getAttribute('aria-label') || '');
  var placeholder = String(el.getAttribute('placeholder') || '');
  var sensitiveTokens = ['password', 'passwd', 'otp', 'totp', 'secret', 'cvv', 'token'];
  var haystack = (nameAttr + ' ' + idAttr + ' ' + testId).toLowerCase();
  var isSensitive = (
    inputType === 'password' ||
    autocomplete.indexOf('password') !== -1 ||
    autocomplete.indexOf('one-time-code') !== -1 ||
    autocomplete.indexOf('cc-') !== -1 ||
    el.getAttribute('data-sensitive') === 'true' ||
    sensitiveTokens.some(function(tok) { return haystack.indexOf(tok) !== -1; })
  );
  function escAttr(v) {
    return v.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  }
  function buildSelector(node) {
    if (node.id && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(node.id)) {
      return '#' + node.id;
    }
    var tid = node.getAttribute && node.getAttribute('data-testid');
    if (tid) return '[data-testid="' + escAttr(tid) + '"]';
    var nm = node.getAttribute && node.getAttribute('name');
    if (nm) return '[name="' + escAttr(nm) + '"]';
    var al = node.getAttribute && node.getAttribute('aria-label');
    if (al) return '[aria-label="' + escAttr(al.slice(0, 64)) + '"]';
    var parts = [];
    var cur = node;
    for (var depth = 0; cur && cur.nodeType === 1 && depth < 3; depth++) {
      var curTag = String(cur.tagName || '').toLowerCase();
      if (!curTag || curTag === 'html' || curTag === 'body') break;
      if (cur.id && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(cur.id)) {
        parts.unshift('#' + cur.id);
        break;
      }
      var idx = 1;
      var sib = cur.previousElementSibling;
      while (sib) {
        if (String(sib.tagName || '').toLowerCase() === curTag) idx++;
        sib = sib.previousElementSibling;
      }
      parts.unshift(curTag + ':nth-of-type(' + idx + ')');
      cur = cur.parentElement;
    }
    return parts.length ? parts.join(' > ') : tag;
  }
  function extractLabel(node) {
    var raw = ariaLabel || placeholder || String(node.getAttribute('title') || '');
    if (!raw && node.id && typeof document.querySelector === 'function') {
      try {
        var lbl = document.querySelector('label[for="' + escAttr(node.id) + '"]');
        if (lbl && lbl.textContent) raw = lbl.textContent;
      } catch (_) {}
    }
    if (!raw && tag !== 'input' && tag !== 'textarea' && tag !== 'select' && !node.isContentEditable) {
      raw = String(node.innerText || node.textContent || '');
    }
    raw = raw.replace(/\s+/g, ' ').trim();
    if (!raw) return null;
    return raw.length > 64 ? raw.slice(0, 64) : raw;
  }
  var sel = buildSelector(el);
  if (sel && sel.length > 160) sel = sel.slice(0, 160);
  return {
    tag: tag,
    selector: sel || null,
    label: extractLabel(el),
    input_type: inputType,
    is_sensitive: !!isSensitive
  };
}
"#;

/// Build a read-only, side-effect-free JavaScript IIFE that inspects the DOM
/// element at viewport coordinates `(x, y)`.
pub fn element_at_point_js(x: f64, y: f64) -> String {
    if !x.is_finite() || !y.is_finite() {
        return "null".to_owned();
    }
    format!(
        "(function(){{try{{{INSPECT_ELEMENT_HELPER_JS}\
         var target=document.elementFromPoint({x},{y});\
         if(!target)return null;\
         var interactive=target.closest&&target.closest('button,a,input,select,textarea,[role=\"button\"],[role=\"link\"],[role=\"tab\"],[role=\"menuitem\"]');\
         return inspectElement(interactive||target);\
         }}catch(_){{return null;}}}})()"
    )
}

/// Build a read-only, side-effect-free JavaScript IIFE that inspects
/// `document.activeElement` (including shadow DOM roots) for sensitivity and
/// selector metadata before recording keyboard input.
pub fn active_element_js() -> String {
    format!(
        "(function(){{try{{{INSPECT_ELEMENT_HELPER_JS}\
         var el=document.activeElement;\
         var hops=0;\
         while(el&&el.shadowRoot&&el.shadowRoot.activeElement&&hops<8){{el=el.shadowRoot.activeElement;hops++;}}\
         if(!el||((el===document.body||el===document.documentElement)&&!el.isContentEditable))return null;\
         return inspectElement(el);\
         }}catch(_){{return null;}}}})()"
    )
}

/// Safely decode a CDP `Runtime.evaluate` return value into [`RecordedElement`].
pub fn parse_recorded_element(value: &Value) -> Option<RecordedElement> {
    let obj = value.as_object()?;
    let tag = obj
        .get("tag")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_ascii_lowercase();
    let selector = obj
        .get("selector")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_SELECTOR_LEN));
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_LABEL_LEN));
    let input_type = obj
        .get("input_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let is_sensitive = obj.get("is_sensitive").and_then(Value::as_bool).unwrap_or(false);

    Some(RecordedElement {
        tag,
        selector,
        label,
        input_type,
        is_sensitive,
    })
}

/// Returns true when a WebSocket mouse event represents a button press.
pub fn is_mouse_press(event: &str) -> bool {
    matches!(event, "down" | "mousedown" | "mousePressed")
}

/// Returns true when a WebSocket mouse event represents a wheel scroll.
pub fn is_mouse_wheel(event: &str) -> bool {
    matches!(event, "wheel" | "mouseWheel")
}

/// Returns true when a WebSocket key event should trigger recording (and
/// active-element sensitivity inspection).
pub fn is_recordable_key_event(event: &str, key: &str) -> bool {
    let is_press = matches!(
        event,
        "down" | "keydown" | "keyDown" | "rawKeyDown" | "char" | "keypress"
    );
    is_press && !is_standalone_modifier_key(key)
}

fn is_standalone_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "" | "Shift" | "Control" | "Alt" | "Meta" | "CapsLock" | "NumLock" | "ScrollLock" | "Dead" | "Unidentified"
    )
}

/// Per-session state machine for Teach-a-Task action recording.
#[derive(Debug)]
pub struct RecorderState {
    active: bool,
    started_at: Option<String>,
    stopped_at: Option<String>,
    start_url: Option<String>,
    steps: Vec<RecordedAction>,
    max_steps: usize,
}

impl Default for RecorderState {
    fn default() -> Self {
        Self::new()
    }
}

impl RecorderState {
    pub const fn new() -> Self {
        Self {
            active: false,
            started_at: None,
            stopped_at: None,
            start_url: None,
            steps: Vec::new(),
            max_steps: MAX_RECORDED_STEPS,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// Start (or restart) recording from `current_url`, clearing prior steps.
    pub fn start(&mut self, current_url: &str) {
        self.active = true;
        self.started_at = Some(now_rfc3339());
        self.stopped_at = None;
        self.start_url = non_empty(current_url);
        self.steps.clear();
    }

    /// Stop active recording while preserving captured steps for review/saving.
    pub fn stop(&mut self) {
        self.active = false;
        self.stopped_at = Some(now_rfc3339());
    }

    /// Clear recorded steps without changing the active flag.
    pub fn clear(&mut self) {
        self.steps.clear();
    }

    /// Build a full snapshot including a freshly synthesized `SKILL.md` draft.
    pub fn snapshot(&self, session_id: &str) -> RecordingSnapshot {
        let mut snap = RecordingSnapshot {
            session_id: session_id.to_owned(),
            recording: self.active,
            started_at: self.started_at.clone(),
            stopped_at: self.stopped_at.clone(),
            start_url: self.start_url.clone(),
            steps: self.steps.clone(),
            draft_markdown: String::new(),
        };
        snap.draft_markdown = synthesize_skill_markdown(DEFAULT_DRAFT_NAME, DEFAULT_DRAFT_DESCRIPTION, &snap);
        snap
    }

    /// Record a direct URL navigation. Returns `true` if `steps.len()` changed.
    pub fn record_navigate(&mut self, url: String) -> bool {
        if !self.active || self.steps.len() >= self.max_steps {
            return false;
        }
        let summary = format!("Navigate to {url}");
        self.push_step(RecordedAction {
            seq: self.next_seq(),
            timestamp: now_rfc3339(),
            kind: RecordedActionKind::Navigate,
            url: Some(url),
            x: None,
            y: None,
            text: None,
            key: None,
            redacted: false,
            element: None,
            summary,
        })
    }

    /// Record a browser history or reload action. Returns `true` if `steps.len()` changed.
    pub fn record_history_action(&mut self, action: NavigateAction, current_url: &str) -> bool {
        if !self.active || self.steps.len() >= self.max_steps {
            return false;
        }
        let (kind, summary) = match action {
            NavigateAction::Back => (RecordedActionKind::Back, "Navigate back".to_owned()),
            NavigateAction::Forward => (RecordedActionKind::Forward, "Navigate forward".to_owned()),
            NavigateAction::Reload => (RecordedActionKind::Reload, "Reload page".to_owned()),
        };
        self.push_step(RecordedAction {
            seq: self.next_seq(),
            timestamp: now_rfc3339(),
            kind,
            url: non_empty(current_url),
            x: None,
            y: None,
            text: None,
            key: None,
            redacted: false,
            element: None,
            summary,
        })
    }

    /// Record a mouse click at `(x, y)` with optional DOM element metadata.
    /// Returns `true` if `steps.len()` changed.
    pub fn record_click(&mut self, x: f64, y: f64, current_url: &str, element: Option<RecordedElement>) -> bool {
        if !self.active || !x.is_finite() || !y.is_finite() || self.steps.len() >= self.max_steps {
            return false;
        }
        let summary = match element.as_ref() {
            Some(el) => format!("Click {}", describe_element(el)),
            None => format!("Click at ({}, {})", x.round() as i64, y.round() as i64),
        };
        self.push_step(RecordedAction {
            seq: self.next_seq(),
            timestamp: now_rfc3339(),
            kind: RecordedActionKind::Click,
            url: non_empty(current_url),
            x: Some(x),
            y: Some(y),
            text: None,
            key: None,
            redacted: false,
            element,
            summary,
        })
    }

    /// Record a wheel scroll, coalescing consecutive scrolls on the same URL.
    /// Returns `true` if `steps.len()` changed.
    pub fn record_scroll(&mut self, x: f64, y: f64, delta_x: f64, delta_y: f64, current_url: &str) -> bool {
        if !self.active || !x.is_finite() || !y.is_finite() {
            return false;
        }
        let url = non_empty(current_url);
        let direction = scroll_direction_label(delta_x, delta_y);
        let summary = format!("Scroll {direction}");

        if let Some(last) = self.steps.last_mut() {
            if last.kind == RecordedActionKind::Scroll && last.url == url {
                last.timestamp = now_rfc3339();
                last.x = Some(x);
                last.y = Some(y);
                last.summary = summary;
                return false;
            }
        }

        if self.steps.len() >= self.max_steps {
            return false;
        }

        self.push_step(RecordedAction {
            seq: self.next_seq(),
            timestamp: now_rfc3339(),
            kind: RecordedActionKind::Scroll,
            url,
            x: Some(x),
            y: Some(y),
            text: None,
            key: None,
            redacted: false,
            element: None,
            summary,
        })
    }

    /// Record a keyboard event with strict secret redaction and keystroke
    /// coalescing. Returns `true` if `steps.len()` changed.
    pub fn record_key(
        &mut self,
        event: &str,
        key: &str,
        text: Option<&str>,
        modifiers: Option<u32>,
        current_url: &str,
        element: Option<RecordedElement>,
    ) -> bool {
        if !self.active || !is_recordable_key_event(event, key) {
            return false;
        }

        let url = non_empty(current_url);
        let mods = modifiers.unwrap_or(0);
        // CDP modifier bitmask: Alt=1, Ctrl=2, Meta=4, Shift=8.
        let has_ctrl_meta_alt = (mods & (1 | 2 | 4)) != 0;

        let printable_text = if has_ctrl_meta_alt {
            None
        } else {
            text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
                .or_else(|| (key.chars().count() == 1 && !key.chars().any(char::is_control)).then_some(key))
        };

        let is_sensitive = match element.as_ref() {
            Some(el) => el.is_sensitive,
            None => self.last_step_is_sensitive_on_url(url.as_deref()),
        };

        // Strict secret redaction: never persist any characters typed into a
        // sensitive element; coalesce all consecutive sensitive keystrokes into
        // a single redacted Type step.
        if is_sensitive && (printable_text.is_some() || matches!(key, "Backspace" | "Delete")) {
            if matches!(key, "Backspace" | "Delete") {
                if let Some(last) = self.steps.last_mut() {
                    if last.kind == RecordedActionKind::Type
                        && last.redacted
                        && same_target(last, element.as_ref(), url.as_deref())
                    {
                        last.timestamp = now_rfc3339();
                    }
                }
                return false;
            }

            if let Some(last) = self.steps.last_mut() {
                if last.kind == RecordedActionKind::Type
                    && last.redacted
                    && same_target(last, element.as_ref(), url.as_deref())
                {
                    last.timestamp = now_rfc3339();
                    last.text = Some(SECRET_PLACEHOLDER.to_owned());
                    last.redacted = true;
                    return false;
                }
            }

            if self.steps.len() >= self.max_steps {
                return false;
            }
            let summary = match element.as_ref() {
                Some(el) => format!("Type sensitive value into {}", describe_element(el)),
                None => "Type sensitive value".to_owned(),
            };
            return self.push_step(RecordedAction {
                seq: self.next_seq(),
                timestamp: now_rfc3339(),
                kind: RecordedActionKind::Type,
                url,
                x: None,
                y: None,
                text: Some(SECRET_PLACEHOLDER.to_owned()),
                key: None,
                redacted: true,
                element,
                summary,
            });
        }

        // Non-sensitive Backspace edits the current coalesced Type buffer.
        if !has_ctrl_meta_alt && key == "Backspace" {
            let mut emptied = false;
            let mut handled = false;
            if let Some(last) = self.steps.last_mut() {
                if last.kind == RecordedActionKind::Type
                    && !last.redacted
                    && same_target(last, element.as_ref(), url.as_deref())
                {
                    handled = true;
                    if let Some(buf) = last.text.as_mut() {
                        buf.pop();
                        emptied = buf.is_empty();
                    }
                    last.timestamp = now_rfc3339();
                    last.summary = format_type_summary(last.text.as_deref().unwrap_or(""), last.element.as_ref());
                }
            }
            if emptied {
                self.steps.pop();
                return true;
            }
            if handled {
                return false;
            }
        }

        // Non-sensitive printable characters coalesce into one Type step.
        if let Some(ch_text) = printable_text {
            if let Some(last) = self.steps.last_mut() {
                if last.kind == RecordedActionKind::Type
                    && !last.redacted
                    && same_target(last, element.as_ref(), url.as_deref())
                {
                    let buf = last.text.get_or_insert_with(String::new);
                    if buf.chars().count() < MAX_TYPED_TEXT_LEN {
                        let remaining = MAX_TYPED_TEXT_LEN.saturating_sub(buf.chars().count());
                        buf.extend(ch_text.chars().take(remaining));
                    }
                    last.timestamp = now_rfc3339();
                    last.summary = format_type_summary(buf, last.element.as_ref());
                    return false;
                }
            }

            if self.steps.len() >= self.max_steps {
                return false;
            }
            let initial_text = truncate_chars(ch_text, MAX_TYPED_TEXT_LEN);
            let summary = format_type_summary(&initial_text, element.as_ref());
            return self.push_step(RecordedAction {
                seq: self.next_seq(),
                timestamp: now_rfc3339(),
                kind: RecordedActionKind::Type,
                url,
                x: None,
                y: None,
                text: Some(initial_text),
                key: None,
                redacted: false,
                element,
                summary,
            });
        }

        // Non-printable keys (Enter, Tab, Escape, shortcuts) flush Type coalescing
        // by pushing a PressKey step.
        if self.steps.len() >= self.max_steps {
            return false;
        }
        let key_label = format_key_combo(key, mods);
        let summary = format!("Press {key_label}");
        self.push_step(RecordedAction {
            seq: self.next_seq(),
            timestamp: now_rfc3339(),
            kind: RecordedActionKind::PressKey,
            url,
            x: None,
            y: None,
            text: None,
            key: Some(key_label),
            redacted: false,
            element,
            summary,
        })
    }

    fn next_seq(&self) -> usize {
        self.steps.len().saturating_add(1)
    }

    fn push_step(&mut self, step: RecordedAction) -> bool {
        if self.steps.len() >= self.max_steps {
            return false;
        }
        self.steps.push(step);
        true
    }

    fn last_step_is_sensitive_on_url(&self, url: Option<&str>) -> bool {
        let Some(last) = self.steps.last() else {
            return false;
        };
        if last.url.as_deref() != url {
            return false;
        }
        last.redacted || last.element.as_ref().is_some_and(|el| el.is_sensitive)
    }
}

/// Synthesize a workspace `SKILL.md` document from a recorded session snapshot.
///
/// Always includes valid YAML frontmatter within the first 8 KiB, never emits
/// plaintext secrets, and documents `browser_request_takeover` whenever
/// sensitive inputs or authentication URLs were observed.
pub fn synthesize_skill_markdown(name: &str, description: &str, snapshot: &RecordingSnapshot) -> String {
    let safe_name = sanitize_single_line(name, MAX_SKILL_NAME_LEN);
    let display_name = if safe_name.is_empty() {
        DEFAULT_DRAFT_NAME
    } else {
        safe_name.as_str()
    };
    let safe_desc = sanitize_single_line(description, MAX_DESCRIPTION_LEN);
    let display_desc = if safe_desc.is_empty() {
        DEFAULT_DRAFT_DESCRIPTION
    } else {
        safe_desc.as_str()
    };

    let requires_takeover = snapshot_requires_takeover(snapshot);

    let mut out = String::new();
    out.push_str(&build_frontmatter(display_name, display_desc));
    out.push('\n');
    let _ = writeln!(out, "# {display_name}\n");
    let _ = writeln!(out, "{display_desc}\n");

    out.push_str("## Prerequisites\n\n");
    out.push_str("- An active persistent browser session (`browser_session_status` / Web Console Live Browser).\n");
    if let Some(start_url) = snapshot.start_url.as_deref().filter(|u| !u.is_empty()) {
        let _ = writeln!(out, "- Starting URL: `{start_url}`.");
    }
    if requires_takeover {
        out.push_str(
            "- **Human takeover required for authentication or sensitive fields**: \
             This workflow touches credentials or a sign-in flow (`{{secret_input}}`). \
             Call `browser_request_takeover` so the human operator can sign in or enter \
             sensitive values directly in the Live Browser before automation resumes.\n",
        );
    }

    out.push_str("\n## Recorded Workflow Steps\n\n");
    if snapshot.steps.is_empty() {
        out.push_str("1. Open the target URL in the persistent browser session and perform the workflow.\n");
        return out;
    }

    for (idx, step) in snapshot.steps.iter().enumerate() {
        let number = idx.saturating_add(1);
        let line = render_markdown_step(step);
        let _ = writeln!(out, "{number}. {line}");
    }
    out
}

/// Validate, synthesize (or normalize user-edited markdown), stage, and
/// atomically activate a recorded workflow as `<workspace>/skills/<name>/SKILL.md`.
pub fn save_recorded_skill(
    workspace_dir: &Path,
    req: &SaveSkillRequest,
    snapshot: &RecordingSnapshot,
) -> Result<SaveSkillResponse, BrowserLiveError> {
    let name = validate_skill_slug(&req.name)?;
    let description = sanitize_single_line(&req.description, MAX_DESCRIPTION_LEN);
    let effective_desc = if description.is_empty() {
        format!("Recorded browser workflow: {name}")
    } else {
        description
    };

    let markdown = resolve_skill_markdown(&name, &effective_desc, req.markdown.as_deref(), snapshot)?;

    let skills_root = crate::skills::skills_dir(workspace_dir);
    std::fs::create_dir_all(&skills_root)
        .map_err(|err| BrowserLiveError::StorageFailed(format!("failed to create skills directory: {err}")))?;

    let existing_target = skills_root.join(&name);
    let overwrite = req.overwrite.unwrap_or(false);
    if let Ok(meta) = std::fs::symlink_metadata(&existing_target) {
        if !overwrite {
            return Err(BrowserLiveError::Conflict(format!(
                "skill `{name}` already exists; pass `overwrite: true` to replace it"
            )));
        }
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(BrowserLiveError::InvalidInput(format!(
                "existing skill entry `{name}` is not a regular directory and cannot be overwritten"
            )));
        }
        let canonical_root = skills_root
            .canonicalize()
            .map_err(|err| BrowserLiveError::StorageFailed(format!("failed to resolve skills directory: {err}")))?;
        let canonical_target = existing_target.canonicalize().map_err(|err| {
            BrowserLiveError::StorageFailed(format!("failed to resolve existing skill directory: {err}"))
        })?;
        if canonical_target.parent() != Some(canonical_root.as_path()) {
            return Err(BrowserLiveError::InvalidInput(format!(
                "refusing to overwrite path outside workspace skills directory: `{name}`"
            )));
        }
        std::fs::remove_dir_all(&canonical_target).map_err(|err| {
            BrowserLiveError::StorageFailed(format!("failed to remove existing skill `{name}`: {err}"))
        })?;
    }

    let (staging, target) = crate::skills::skill_staging_paths(&skills_root, &name)
        .map_err(|err| BrowserLiveError::Conflict(err.to_string()))?;

    let staged_result = (|| -> Result<(), BrowserLiveError> {
        std::fs::create_dir_all(&staging)
            .map_err(|err| BrowserLiveError::StorageFailed(format!("failed to create staging directory: {err}")))?;
        std::fs::write(staging.join("SKILL.md"), markdown.as_bytes())
            .map_err(|err| BrowserLiveError::StorageFailed(format!("failed to write staged SKILL.md: {err}")))?;
        crate::skills::activate_staged_skill(&staging, &target, workspace_dir)
            .map_err(|err| BrowserLiveError::StorageFailed(format!("failed to activate skill `{name}`: {err}")))?;
        Ok(())
    })();

    if let Err(err) = staged_result {
        crate::skills::cleanup_staged_skill(&staging);
        return Err(err);
    }

    Ok(SaveSkillResponse {
        saved: true,
        path: format!("skills/{name}/SKILL.md"),
        name,
        markdown,
    })
}

fn validate_skill_slug(raw: &str) -> Result<String, BrowserLiveError> {
    let trimmed = raw.trim();
    crate::skills::validate_skill_name(trimmed).map_err(|err| BrowserLiveError::InvalidInput(err.to_string()))?;

    let mut bytes = trimmed.bytes();
    let valid_first = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let valid_rest = bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !valid_first || !valid_rest || trimmed.len() > MAX_SKILL_NAME_LEN {
        return Err(BrowserLiveError::InvalidInput(format!(
            "skill name must match [a-z0-9][a-z0-9_-]{{0,{}}}",
            MAX_SKILL_NAME_LEN.saturating_sub(1)
        )));
    }
    Ok(trimmed.to_owned())
}

fn resolve_skill_markdown(
    name: &str,
    description: &str,
    custom_markdown: Option<&str>,
    snapshot: &RecordingSnapshot,
) -> Result<String, BrowserLiveError> {
    let final_md = match custom_markdown.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let normalized = raw.replace("\r\n", "\n");
            if let Some(after_open) = normalized.strip_prefix("---\n") {
                let window = char_safe_prefix(&normalized, FRONTMATTER_WINDOW_BYTES);
                let Some(window_rest) = window.strip_prefix("---\n") else {
                    return Err(BrowserLiveError::InvalidInput(
                        "invalid SKILL.md YAML frontmatter header".to_owned(),
                    ));
                };
                let Some(end_idx) = window_rest.find("\n---") else {
                    return Err(BrowserLiveError::InvalidInput(
                        "SKILL.md frontmatter must close with `---` within the first 8 KiB".to_owned(),
                    ));
                };
                let frontmatter = after_open.get(..end_idx).unwrap_or_default();
                let has_name = frontmatter.lines().any(|line| line.trim_start().starts_with("name:"));
                let has_desc = frontmatter
                    .lines()
                    .any(|line| line.trim_start().starts_with("description:"));
                if !has_name || !has_desc {
                    return Err(BrowserLiveError::InvalidInput(
                        "SKILL.md frontmatter must include both `name:` and `description:`".to_owned(),
                    ));
                }
                normalized
            } else {
                format!("{}\n{}", build_frontmatter(name, description), normalized)
            }
        }
        None => synthesize_skill_markdown(name, description, snapshot),
    };

    if final_md.len() > MAX_SKILL_MARKDOWN_BYTES {
        return Err(BrowserLiveError::InvalidInput(format!(
            "SKILL.md exceeds maximum size of {} KiB",
            MAX_SKILL_MARKDOWN_BYTES / 1024
        )));
    }

    Ok(final_md)
}

fn build_frontmatter(name: &str, description: &str) -> String {
    let escaped_name = yaml_quoted_scalar(name);
    let escaped_desc = yaml_quoted_scalar(description);
    format!("---\nname: {escaped_name}\ndescription: {escaped_desc}\n---\n")
}

fn yaml_quoted_scalar(raw: &str) -> String {
    let clean = sanitize_single_line(raw, MAX_DESCRIPTION_LEN);
    serde_json::to_string(&clean).unwrap_or_else(|_| "\"\"".to_owned())
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    truncate_chars(collapsed.trim(), max_chars)
}

fn char_safe_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn same_target(prev: &RecordedAction, element: Option<&RecordedElement>, url: Option<&str>) -> bool {
    if prev.url.as_deref() != url {
        return false;
    }
    match (prev.element.as_ref(), element) {
        (Some(a), Some(b)) => a.tag == b.tag && a.selector == b.selector && a.is_sensitive == b.is_sensitive,
        (None, None) | (Some(_), None) => true,
        (None, Some(_)) => false,
    }
}

fn describe_element(el: &RecordedElement) -> String {
    match (el.label.as_deref(), el.selector.as_deref()) {
        (Some(label), Some(sel)) => format!("**{label}** (`{sel}`)"),
        (Some(label), None) => format!("**{label}** (`<{}>`)", el.tag),
        (None, Some(sel)) => format!("`{sel}`"),
        (None, None) => format!("`<{}>`", el.tag),
    }
}

fn format_type_summary(text: &str, element: Option<&RecordedElement>) -> String {
    let preview = truncate_chars(text, MAX_SUMMARY_PREVIEW_LEN);
    match element {
        Some(el) => format!("Type \"{preview}\" into {}", describe_element(el)),
        None => format!("Type \"{preview}\""),
    }
}

fn format_key_combo(key: &str, modifiers: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if modifiers & 2 != 0 {
        parts.push("Ctrl");
    }
    if modifiers & 4 != 0 {
        parts.push("Meta");
    }
    if modifiers & 1 != 0 {
        parts.push("Alt");
    }
    if modifiers & 8 != 0 && key.chars().count() > 1 {
        parts.push("Shift");
    }
    if parts.is_empty() {
        key.to_owned()
    } else {
        let mut out = parts.join("+");
        out.push('+');
        out.push_str(key);
        out
    }
}

fn scroll_direction_label(delta_x: f64, delta_y: f64) -> &'static str {
    if delta_y.abs() >= delta_x.abs() {
        if delta_y < 0.0 { "up" } else { "down" }
    } else if delta_x < 0.0 {
        "left"
    } else {
        "right"
    }
}

fn snapshot_requires_takeover(snapshot: &RecordingSnapshot) -> bool {
    if snapshot.start_url.as_deref().is_some_and(looks_like_auth_url) {
        return true;
    }
    snapshot.steps.iter().any(|step| {
        step.redacted
            || step.element.as_ref().is_some_and(|el| el.is_sensitive)
            || step.url.as_deref().is_some_and(looks_like_auth_url)
    })
}

fn looks_like_auth_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    [
        "/login",
        "/signin",
        "/sign-in",
        "/auth",
        "/oauth",
        "/sso",
        "/2fa",
        "/mfa",
        "login.",
        "signin.",
        "accounts.",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn render_markdown_step(step: &RecordedAction) -> String {
    match step.kind {
        RecordedActionKind::Navigate => {
            let url = step.url.as_deref().unwrap_or("about:blank");
            format!("Navigate to `{url}`.")
        }
        RecordedActionKind::Back => "Navigate back in browser history.".to_owned(),
        RecordedActionKind::Forward => "Navigate forward in browser history.".to_owned(),
        RecordedActionKind::Reload => "Reload the current page.".to_owned(),
        RecordedActionKind::Click => match step.element.as_ref() {
            Some(el) => format!("Click {}.", describe_element(el)),
            None => match (step.x, step.y) {
                (Some(x), Some(y)) => format!(
                    "Click at viewport coordinates ({}, {}).",
                    x.round() as i64,
                    y.round() as i64
                ),
                _ => "Click the target element.".to_owned(),
            },
        },
        RecordedActionKind::Type => {
            if step.redacted || step.element.as_ref().is_some_and(|el| el.is_sensitive) {
                let target = step
                    .element
                    .as_ref()
                    .map_or_else(|| "the sensitive input".to_owned(), describe_element);
                format!(
                    "Enter `{SECRET_PLACEHOLDER}` into {target} via `browser_request_takeover` (never hardcode secrets)."
                )
            } else {
                let text = step.text.as_deref().unwrap_or("");
                let escaped = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned());
                match step.element.as_ref() {
                    Some(el) => format!("Type {escaped} into {}.", describe_element(el)),
                    None => format!("Type {escaped}."),
                }
            }
        }
        RecordedActionKind::PressKey => {
            let key = step.key.as_deref().unwrap_or("Enter");
            match step.element.as_ref() {
                Some(el) => format!("Press `{key}` on {}.", describe_element(el)),
                None => format!("Press `{key}`."),
            }
        }
        RecordedActionKind::Scroll => format!("{}.", step.summary),
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}
