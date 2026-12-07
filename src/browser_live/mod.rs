//! Native persistent browser live-view hub.
//!
//! Coordinates persistent Chromium sessions, CDP screencast streaming, human
//! takeover state transitions, and input passthrough for both the Gateway
//! REST/WebSocket plane and native PRX tools.

pub mod cdp;
pub mod launcher;
pub mod recorder;
pub mod types;

use cdp::{CdpCommand, CdpSessionSink, spawn_cdp_actor};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use recorder::{DOM_INSPECT_TIMEOUT, RecorderState};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::process::Child;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
pub use types::{
    BrowserControlState, BrowserLiveError, BrowserSessionSummary, BrowserWsClientCommand, BrowserWsServerEvent,
    CreateBrowserSessionRequest, NavigateAction, NavigateBrowserRequest, RecordedAction, RecordedActionKind,
    RecordedElement, RecordingSnapshot, SaveSkillRequest, SaveSkillResponse, clamp_viewport, sanitize_profile_name,
    validate_navigation_url,
};

const EVENTS_BROADCAST_CAPACITY: usize = 64;
const CDP_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

static SHARED_HUB: OnceLock<Arc<BrowserLiveHub>> = OnceLock::new();

struct SessionMeta {
    id: String,
    profile: String,
    state: BrowserControlState,
    reason: Option<String>,
    url: String,
    title: String,
    viewport_width: u32,
    viewport_height: u32,
    viewer_count: usize,
    created_at: String,
    updated_at: String,
    requested_at: Option<String>,
    external_cdp: bool,
}

impl SessionMeta {
    fn to_summary(&self, recording: bool, recorded_steps: usize) -> BrowserSessionSummary {
        BrowserSessionSummary {
            id: self.id.clone(),
            profile: self.profile.clone(),
            state: self.state,
            reason: self.reason.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            viewer_count: self.viewer_count,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            requested_at: self.requested_at.clone(),
            external_cdp: self.external_cdp,
            recording,
            recorded_steps,
        }
    }
}

struct BrowserSessionEntry {
    meta: RwLock<SessionMeta>,
    recorder: Mutex<RecorderState>,
    events_tx: broadcast::Sender<BrowserWsServerEvent>,
    cdp_tx: mpsc::Sender<CdpCommand>,
    release_notify: Arc<Notify>,
    child: tokio::sync::Mutex<Option<Child>>,
    cdp_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BrowserSessionEntry {
    fn summary(&self) -> BrowserSessionSummary {
        let (recording, recorded_steps) = {
            let rec = self.recorder.lock();
            (rec.is_active(), rec.step_count())
        };
        self.meta.read().to_summary(recording, recorded_steps)
    }

    fn broadcast_state(&self) -> BrowserSessionSummary {
        let summary = self.summary();
        let _ = self.events_tx.send(BrowserWsServerEvent::State {
            session: summary.clone(),
        });
        summary
    }
}

struct EntryCdpSink {
    entry: OnceLock<std::sync::Weak<BrowserSessionEntry>>,
}

impl EntryCdpSink {
    const fn new() -> Self {
        Self { entry: OnceLock::new() }
    }

    fn bind(&self, entry: &Arc<BrowserSessionEntry>) {
        let _ = self.entry.set(Arc::downgrade(entry));
    }

    fn upgrade(&self) -> Option<Arc<BrowserSessionEntry>> {
        self.entry.get().and_then(std::sync::Weak::upgrade)
    }
}

impl CdpSessionSink for EntryCdpSink {
    fn current_url_and_title(&self) -> (String, String) {
        let Some(entry) = self.upgrade() else {
            return (String::new(), String::new());
        };
        let guard = entry.meta.read();
        (guard.url.clone(), guard.title.clone())
    }

    fn update_page_info(&self, url: Option<String>, title: Option<String>) {
        let Some(entry) = self.upgrade() else {
            return;
        };
        let mut changed = false;
        {
            let mut guard = entry.meta.write();
            if let Some(new_url) = url.filter(|u| !u.is_empty()) {
                if guard.url != new_url {
                    guard.url = new_url;
                    changed = true;
                }
            }
            if let Some(new_title) = title {
                if guard.title != new_title {
                    guard.title = new_title;
                    changed = true;
                }
            }
            if changed {
                guard.updated_at = now_rfc3339();
            }
        }
        if changed {
            entry.broadcast_state();
        }
    }

    fn mark_disconnected(&self, message: String) {
        let Some(entry) = self.upgrade() else {
            return;
        };
        {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return;
            }
            guard.state = BrowserControlState::Closed;
            guard.updated_at = now_rfc3339();
        }
        let _ = entry.events_tx.send(BrowserWsServerEvent::Error { message });
        entry.broadcast_state();
        entry.release_notify.notify_waiters();
    }
}

/// Active WebSocket viewer subscription with RAII screencast reference counting.
///
/// Dropping the guard decrements `viewer_count` and sends `Page.stopScreencast`
/// when the last viewer disconnects.
pub struct BrowserViewerSubscription {
    pub initial_summary: BrowserSessionSummary,
    pub receiver: broadcast::Receiver<BrowserWsServerEvent>,
    entry: Arc<BrowserSessionEntry>,
    detached: bool,
}

impl BrowserViewerSubscription {
    /// Explicitly detach the viewer and stop screencast if this was the last one.
    pub async fn detach(mut self) {
        self.detached = true;
        let should_stop = decrement_viewer(&self.entry);
        if should_stop {
            let _ = self.entry.cdp_tx.send(CdpCommand::StopScreencast).await;
        }
    }
}

impl Drop for BrowserViewerSubscription {
    fn drop(&mut self) {
        if self.detached {
            return;
        }
        self.detached = true;
        let should_stop = decrement_viewer(&self.entry);
        if should_stop {
            let _ = self.entry.cdp_tx.try_send(CdpCommand::StopScreencast);
        }
    }
}

fn decrement_viewer(entry: &BrowserSessionEntry) -> bool {
    let should_stop = {
        let mut guard = entry.meta.write();
        guard.viewer_count = guard.viewer_count.saturating_sub(1);
        guard.updated_at = now_rfc3339();
        guard.viewer_count == 0 && guard.state != BrowserControlState::Closed
    };
    entry.broadcast_state();
    should_stop
}

/// Process-wide coordinator for persistent browser live-view sessions.
pub struct BrowserLiveHub {
    workspace_dir: RwLock<PathBuf>,
    sessions: RwLock<HashMap<String, Arc<BrowserSessionEntry>>>,
}

impl Default for BrowserLiveHub {
    fn default() -> Self {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::new(dir)
    }
}

impl BrowserLiveHub {
    /// Create a new isolated hub rooted at `workspace_dir`.
    pub fn new(workspace_dir: PathBuf) -> Self {
        Self {
            workspace_dir: RwLock::new(workspace_dir),
            sessions: RwLock::new(HashMap::new()),
        }
    }

    /// Return the process-wide shared hub instance used by gateway and tools.
    pub fn shared() -> Arc<Self> {
        Arc::clone(SHARED_HUB.get_or_init(|| Arc::new(Self::default())))
    }

    /// Update the workspace directory used for persistent browser profile storage.
    pub fn set_workspace_dir(&self, dir: PathBuf) {
        *self.workspace_dir.write() = dir;
    }

    /// List all tracked browser sessions, newest first.
    pub fn list_sessions(&self) -> Vec<BrowserSessionSummary> {
        let mut list: Vec<BrowserSessionSummary> = self.sessions.read().values().map(|entry| entry.summary()).collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    /// Fetch the current summary for one session.
    pub fn get_session(&self, id: &str) -> Result<BrowserSessionSummary, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        Ok(entry.summary())
    }

    /// Launch or attach a persistent Chromium session and open its CDP channel.
    pub async fn create_session(
        &self,
        req: CreateBrowserSessionRequest,
    ) -> Result<BrowserSessionSummary, BrowserLiveError> {
        let profile = sanitize_profile_name(req.profile.as_deref())?;
        let start_url = match req.start_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(url) => validate_navigation_url(url)?,
            None => "about:blank".to_owned(),
        };
        let (viewport_width, viewport_height) = clamp_viewport(req.viewport_width, req.viewport_height);
        let headed = req.headed.unwrap_or(false);
        let workspace_dir = self.workspace_dir.read().clone();

        let mut launched = launcher::launch_or_attach(
            &workspace_dir,
            &profile,
            &start_url,
            req.cdp_url.as_deref(),
            viewport_width,
            viewport_height,
            headed,
        )
        .await?;

        let id = format!(
            "brw-{}",
            uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(12)
                .collect::<String>()
        );
        let now = now_rfc3339();
        let (events_tx, _) = broadcast::channel(EVENTS_BROADCAST_CAPACITY);
        let release_notify = Arc::new(Notify::new());
        let sink = Arc::new(EntryCdpSink::new());

        let (cdp_tx, cdp_task) = match spawn_cdp_actor(
            &launched.ws_debugger_url,
            events_tx.clone(),
            Arc::clone(&sink) as Arc<dyn CdpSessionSink>,
        )
        .await
        {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(mut child) = launched.child.take() {
                    launcher::terminate_child(&mut child).await;
                }
                return Err(err);
            }
        };

        let entry = Arc::new(BrowserSessionEntry {
            meta: RwLock::new(SessionMeta {
                id: id.clone(),
                profile,
                state: BrowserControlState::AiControl,
                reason: None,
                url: launched.initial_url,
                title: launched.initial_title,
                viewport_width,
                viewport_height,
                viewer_count: 0,
                created_at: now.clone(),
                updated_at: now,
                requested_at: None,
                external_cdp: launched.external_cdp,
            }),
            recorder: Mutex::new(RecorderState::new()),
            events_tx,
            cdp_tx,
            release_notify,
            child: tokio::sync::Mutex::new(launched.child.take()),
            cdp_task: Mutex::new(Some(cdp_task)),
        });
        sink.bind(&entry);
        let summary = entry.summary();
        self.sessions.write().insert(id, entry);
        Ok(summary)
    }

    /// Explicitly hand control of a session to the human operator.
    pub fn take_control(&self, id: &str) -> Result<BrowserSessionSummary, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(id.to_owned()));
            }
            guard.state = BrowserControlState::HumanControl;
            guard.updated_at = now_rfc3339();
        }
        Ok(entry.broadcast_state())
    }

    /// Release human control back to the AI agent and wake any waiting takeover tool.
    pub fn release_control(&self, id: &str) -> Result<BrowserSessionSummary, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(id.to_owned()));
            }
            guard.state = BrowserControlState::AiControl;
            guard.reason = None;
            guard.requested_at = None;
            guard.updated_at = now_rfc3339();
        }
        let summary = entry.broadcast_state();
        entry.release_notify.notify_waiters();
        Ok(summary)
    }

    /// Request human takeover on an existing or newly created session.
    ///
    /// Returns the updated session summary together with the `Notify` handle
    /// signalled when the human releases control (or the session closes).
    pub async fn request_takeover(
        &self,
        session_id: Option<&str>,
        reason: String,
        url: Option<&str>,
    ) -> Result<(BrowserSessionSummary, Arc<Notify>), BrowserLiveError> {
        let validated_url = match url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(validate_navigation_url(raw)?),
            None => None,
        };

        let (entry, created_fresh) = if let Some(id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let found = self.find_entry(id)?;
            if found.meta.read().state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(id.to_owned()));
            }
            (found, false)
        } else if let Some(existing) = self.most_recent_open_entry() {
            (existing, false)
        } else {
            let summary = self
                .create_session(CreateBrowserSessionRequest {
                    start_url: validated_url.clone(),
                    ..CreateBrowserSessionRequest::default()
                })
                .await?;
            let found = self.find_entry(&summary.id)?;
            (found, true)
        };

        if let Some(target_url) = validated_url {
            if !created_fresh {
                self.navigate_entry(&entry, target_url).await?;
            }
        }

        let now = now_rfc3339();
        {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(guard.id.clone()));
            }
            guard.state = BrowserControlState::TakeoverRequested;
            guard.reason = Some(reason);
            guard.requested_at = Some(now.clone());
            guard.updated_at = now;
        }
        let summary = entry.broadcast_state();
        Ok((summary, Arc::clone(&entry.release_notify)))
    }

    /// Navigate a browser session to a validated URL or execute back/forward/reload.
    pub async fn navigate(
        &self,
        id: &str,
        req: NavigateBrowserRequest,
    ) -> Result<BrowserSessionSummary, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        if entry.meta.read().state == BrowserControlState::Closed {
            return Err(BrowserLiveError::Closed(id.to_owned()));
        }

        if let Some(raw_url) = req.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let validated = validate_navigation_url(raw_url)?;
            self.navigate_entry(&entry, validated.clone()).await?;
            if entry.recorder.lock().is_active() {
                entry.recorder.lock().record_navigate(validated);
            }
            return Ok(entry.broadcast_state());
        }

        let Some(action) = req.action else {
            return Err(BrowserLiveError::InvalidInput(
                "navigate requires either `url` or `action` (back, forward, reload)".to_owned(),
            ));
        };
        self.dispatch_history_action(&entry, action).await?;
        if entry.recorder.lock().is_active() {
            let current_url = entry.meta.read().url.clone();
            entry.recorder.lock().record_history_action(action, &current_url);
        }
        Ok(entry.broadcast_state())
    }

    /// Start Teach-a-Task recording on a live session, promoting `AiControl`
    /// (or `TakeoverRequested`) to `HumanControl` so the human can immediately
    /// demonstrate the workflow.
    pub fn start_recording(&self, id: &str) -> Result<(BrowserSessionSummary, RecordingSnapshot), BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let current_url = {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(id.to_owned()));
            }
            if matches!(
                guard.state,
                BrowserControlState::AiControl | BrowserControlState::TakeoverRequested
            ) {
                guard.state = BrowserControlState::HumanControl;
            }
            guard.updated_at = now_rfc3339();
            guard.url.clone()
        };
        let snapshot = {
            let mut rec = entry.recorder.lock();
            rec.start(&current_url);
            rec.snapshot(id)
        };
        let summary = entry.broadcast_state();
        Ok((summary, snapshot))
    }

    /// Stop Teach-a-Task recording on a session and return the current steps
    /// plus synthesized draft `SKILL.md`.
    pub fn stop_recording(&self, id: &str) -> Result<(BrowserSessionSummary, RecordingSnapshot), BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let snapshot = {
            let mut rec = entry.recorder.lock();
            rec.stop();
            rec.snapshot(id)
        };
        entry.meta.write().updated_at = now_rfc3339();
        let summary = entry.broadcast_state();
        Ok((summary, snapshot))
    }

    /// Fetch the current Teach-a-Task recording snapshot and live `SKILL.md` draft.
    pub fn get_recording(&self, id: &str) -> Result<RecordingSnapshot, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let snapshot = entry.recorder.lock().snapshot(id);
        Ok(snapshot)
    }

    /// Clear recorded steps on a session and broadcast updated state.
    pub fn clear_recording(&self, id: &str) -> Result<RecordingSnapshot, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let snapshot = {
            let mut rec = entry.recorder.lock();
            rec.clear();
            rec.snapshot(id)
        };
        entry.meta.write().updated_at = now_rfc3339();
        entry.broadcast_state();
        Ok(snapshot)
    }

    /// Atomically synthesize and save the session's recorded workflow into the
    /// workspace `skills/<name>/SKILL.md` catalog.
    pub async fn save_recording_as_skill(
        &self,
        id: &str,
        req: SaveSkillRequest,
    ) -> Result<SaveSkillResponse, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let snapshot = entry.recorder.lock().snapshot(id);
        let workspace_dir = self.workspace_dir.read().clone();
        tokio::task::spawn_blocking(move || recorder::save_recorded_skill(&workspace_dir, &req, &snapshot))
            .await
            .map_err(|err| BrowserLiveError::StorageFailed(format!("skill save task failed: {err}")))?
    }

    /// Subscribe a live WebSocket viewer, starting CDP screencast on `0 -> 1`.
    pub async fn subscribe(&self, id: &str) -> Result<BrowserViewerSubscription, BrowserLiveError> {
        let entry = self.find_entry(id)?;
        let (should_start, width, height) = {
            let mut guard = entry.meta.write();
            if guard.state == BrowserControlState::Closed {
                return Err(BrowserLiveError::Closed(id.to_owned()));
            }
            let prev = guard.viewer_count;
            guard.viewer_count = prev.saturating_add(1);
            guard.updated_at = now_rfc3339();
            (prev == 0, guard.viewport_width, guard.viewport_height)
        };
        let receiver = entry.events_tx.subscribe();
        let summary = entry.broadcast_state();
        if should_start {
            if let Err(err) = entry
                .cdp_tx
                .send(CdpCommand::StartScreencast {
                    max_width: width,
                    max_height: height,
                })
                .await
            {
                let _ = decrement_viewer(&entry);
                return Err(BrowserLiveError::CdpFailed(format!(
                    "failed to start CDP screencast: {err}"
                )));
            }
        }
        Ok(BrowserViewerSubscription {
            initial_summary: summary,
            receiver,
            entry,
            detached: false,
        })
    }

    /// Process a client input/control command from a live WebSocket viewer.
    ///
    /// Returns `Ok(true)` if handled/forwarded, or `Ok(false)` when the session
    /// is currently under `AiControl` and input is intentionally not forwarded.
    pub async fn send_input(&self, id: &str, cmd: BrowserWsClientCommand) -> Result<bool, BrowserLiveError> {
        match cmd {
            BrowserWsClientCommand::Takeover => {
                self.take_control(id)?;
                return Ok(true);
            }
            BrowserWsClientCommand::Release => {
                self.release_control(id)?;
                return Ok(true);
            }
            _ => {}
        }

        let entry = self.find_entry(id)?;
        let promoted = {
            let mut guard = entry.meta.write();
            match guard.state {
                BrowserControlState::Closed => return Err(BrowserLiveError::Closed(id.to_owned())),
                BrowserControlState::AiControl => return Ok(false),
                BrowserControlState::TakeoverRequested => {
                    guard.state = BrowserControlState::HumanControl;
                    guard.updated_at = now_rfc3339();
                    true
                }
                BrowserControlState::HumanControl => false,
            }
        };
        if promoted {
            entry.broadcast_state();
        }

        let is_recording = entry.recorder.lock().is_active();

        match cmd {
            BrowserWsClientCommand::Mouse {
                event,
                x,
                y,
                button,
                click_count,
                delta_x,
                delta_y,
            } => {
                let record_click = is_recording && recorder::is_mouse_press(&event);
                let record_scroll = is_recording && recorder::is_mouse_wheel(&event);
                // Inspect the DOM element at (x, y) BEFORE dispatching mousePressed
                // so clicks that navigate or close modals still capture target metadata.
                let inspected = if record_click {
                    evaluate_dom_element(&entry, recorder::element_at_point_js(x, y)).await
                } else {
                    None
                };

                entry
                    .cdp_tx
                    .send(CdpCommand::Mouse {
                        event,
                        x,
                        y,
                        button,
                        click_count,
                        delta_x,
                        delta_y,
                    })
                    .await
                    .map_err(|_| BrowserLiveError::CdpFailed("CDP channel closed".to_owned()))?;

                if record_click {
                    let current_url = entry.meta.read().url.clone();
                    if entry.recorder.lock().record_click(x, y, &current_url, inspected) {
                        entry.broadcast_state();
                    }
                } else if record_scroll {
                    let current_url = entry.meta.read().url.clone();
                    let dx = delta_x.filter(|v| v.is_finite()).unwrap_or(0.0);
                    let dy = delta_y.filter(|v| v.is_finite()).unwrap_or(0.0);
                    if entry.recorder.lock().record_scroll(x, y, dx, dy, &current_url) {
                        entry.broadcast_state();
                    }
                }
            }
            BrowserWsClientCommand::Key {
                event,
                key,
                code,
                text,
                modifiers,
            } => {
                let should_record = is_recording && recorder::is_recordable_key_event(&event, &key);
                // Inspect document.activeElement sensitivity BEFORE storing or
                // forwarding so password/OTP fields are redacted strictly and
                // focus-changing keys (Tab/Enter) still reflect the focused input.
                let inspected = if should_record {
                    evaluate_dom_element(&entry, recorder::active_element_js()).await
                } else {
                    None
                };

                entry
                    .cdp_tx
                    .send(CdpCommand::Key {
                        event: event.clone(),
                        key: key.clone(),
                        code,
                        text: text.clone(),
                        modifiers,
                    })
                    .await
                    .map_err(|_| BrowserLiveError::CdpFailed("CDP channel closed".to_owned()))?;

                if should_record {
                    let current_url = entry.meta.read().url.clone();
                    if entry.recorder.lock().record_key(
                        &event,
                        &key,
                        text.as_deref(),
                        modifiers,
                        &current_url,
                        inspected,
                    ) {
                        entry.broadcast_state();
                    }
                }
            }
            BrowserWsClientCommand::Navigate { url } => {
                let validated = validate_navigation_url(&url)?;
                self.navigate_entry(&entry, validated.clone()).await?;
                if is_recording {
                    entry.recorder.lock().record_navigate(validated);
                }
                entry.broadcast_state();
            }
            BrowserWsClientCommand::Reload => {
                self.dispatch_history_action(&entry, NavigateAction::Reload).await?;
                if is_recording {
                    let current_url = entry.meta.read().url.clone();
                    entry
                        .recorder
                        .lock()
                        .record_history_action(NavigateAction::Reload, &current_url);
                }
                entry.broadcast_state();
            }
            BrowserWsClientCommand::Back => {
                self.dispatch_history_action(&entry, NavigateAction::Back).await?;
                if is_recording {
                    let current_url = entry.meta.read().url.clone();
                    entry
                        .recorder
                        .lock()
                        .record_history_action(NavigateAction::Back, &current_url);
                }
                entry.broadcast_state();
            }
            BrowserWsClientCommand::Forward => {
                self.dispatch_history_action(&entry, NavigateAction::Forward).await?;
                if is_recording {
                    let current_url = entry.meta.read().url.clone();
                    entry
                        .recorder
                        .lock()
                        .record_history_action(NavigateAction::Forward, &current_url);
                }
                entry.broadcast_state();
            }
            BrowserWsClientCommand::Takeover | BrowserWsClientCommand::Release => {}
        }

        Ok(true)
    }

    /// Close a session: stop CDP, terminate only its spawned browser child, and
    /// transition the session to `Closed`.
    pub async fn close_session(&self, id: &str) -> Result<(), BrowserLiveError> {
        let entry = self
            .sessions
            .write()
            .remove(id)
            .ok_or_else(|| BrowserLiveError::NotFound(id.to_owned()))?;

        {
            let mut guard = entry.meta.write();
            guard.state = BrowserControlState::Closed;
            guard.updated_at = now_rfc3339();
        }
        entry.broadcast_state();
        entry.release_notify.notify_waiters();

        let _ = entry.cdp_tx.try_send(CdpCommand::Close);
        let task = entry.cdp_task.lock().take();
        if let Some(handle) = task {
            let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
        }

        let mut child_guard = entry.child.lock().await;
        if let Some(mut child) = child_guard.take() {
            launcher::terminate_child(&mut child).await;
        }
        Ok(())
    }

    fn find_entry(&self, id: &str) -> Result<Arc<BrowserSessionEntry>, BrowserLiveError> {
        self.sessions
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| BrowserLiveError::NotFound(id.to_owned()))
    }

    fn most_recent_open_entry(&self) -> Option<Arc<BrowserSessionEntry>> {
        self.sessions
            .read()
            .values()
            .filter(|entry| entry.meta.read().state != BrowserControlState::Closed)
            .max_by(|a, b| a.meta.read().updated_at.cmp(&b.meta.read().updated_at))
            .cloned()
    }

    async fn navigate_entry(&self, entry: &BrowserSessionEntry, url: String) -> Result<(), BrowserLiveError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        entry
            .cdp_tx
            .send(CdpCommand::Navigate {
                url: url.clone(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| BrowserLiveError::CdpFailed("CDP channel closed".to_owned()))?;
        await_cdp_reply(reply_rx).await?;
        let mut guard = entry.meta.write();
        guard.url = url;
        guard.updated_at = now_rfc3339();
        Ok(())
    }

    async fn dispatch_history_action(
        &self,
        entry: &BrowserSessionEntry,
        action: NavigateAction,
    ) -> Result<(), BrowserLiveError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let cmd = match action {
            NavigateAction::Back => CdpCommand::Back { reply: reply_tx },
            NavigateAction::Forward => CdpCommand::Forward { reply: reply_tx },
            NavigateAction::Reload => CdpCommand::Reload { reply: reply_tx },
        };
        entry
            .cdp_tx
            .send(cmd)
            .await
            .map_err(|_| BrowserLiveError::CdpFailed("CDP channel closed".to_owned()))?;
        await_cdp_reply(reply_rx).await?;
        entry.meta.write().updated_at = now_rfc3339();
        Ok(())
    }
}

async fn evaluate_dom_element(entry: &BrowserSessionEntry, expression: String) -> Option<RecordedElement> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tokio::time::timeout(
        DOM_INSPECT_TIMEOUT,
        entry.cdp_tx.send(CdpCommand::Evaluate {
            expression,
            reply: reply_tx,
        }),
    )
    .await
    .is_err()
    {
        tracing::debug!("timed out enqueuing CDP DOM inspection");
        return None;
    }

    match tokio::time::timeout(DOM_INSPECT_TIMEOUT, reply_rx).await {
        Ok(Ok(Ok(value))) => recorder::parse_recorded_element(&value),
        Ok(Ok(Err(err))) => {
            tracing::debug!(error = %err, "CDP DOM inspection returned error");
            None
        }
        Ok(Err(_)) => {
            tracing::debug!("CDP DOM inspection actor dropped reply");
            None
        }
        Err(_) => {
            tracing::debug!("CDP DOM inspection timed out");
            None
        }
    }
}

async fn await_cdp_reply(reply_rx: oneshot::Receiver<Result<(), String>>) -> Result<(), BrowserLiveError> {
    match tokio::time::timeout(CDP_COMMAND_TIMEOUT, reply_rx).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(msg))) => Err(BrowserLiveError::CdpFailed(msg)),
        Ok(Err(_)) => Err(BrowserLiveError::CdpFailed("CDP actor terminated".to_owned())),
        Err(_) => Err(BrowserLiveError::CdpFailed("CDP command timed out".to_owned())),
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}
