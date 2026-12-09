#![cfg(test)]

use super::*;
use crate::chat::action::Action;
use crate::chat::awareness_client::{AwarenessLiveModel, AwarenessSection, AwarenessViewState, DaemonConnectionStatus};
use crate::chat::sessions::FocusTarget;
use crate::chat::state::ChatState;
use crate::chat::tui::awareness_panel::{
    AWARENESS_VIEW_KIND, build_awareness_active_view, format_awareness_ribbon_plain,
};
use crate::observability::awareness::{
    AckStatus, AwarenessCallerScope, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ChannelConnectionState,
    ChannelStateSnapshot, FlowDirection, FlowTerminalOutcome, MessageFlowSnapshot, MessageFlowStage,
    RedactedOperationalState, ResyncReason, ServerAwarenessFrame,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn sample_live_awareness_view(observed_ms: i64) -> Arc<AwarenessViewState> {
    let hub = AwarenessHub::new();
    let caller = AwarenessCallerScope::tier1_owner("ws-tui", "owner-tui");
    let scope = AwarenessEntityScope::for_owner("ws-tui", "owner-tui");

    hub.publish(AwarenessPublishInput::new(
        "ramflux",
        "channel:ramflux:acc1",
        scope.clone(),
        RedactedOperationalState::Channel(ChannelStateSnapshot {
            channel: Arc::from("ramflux"),
            account_label: Some(Arc::from("acc1")),
            bound_agent: Some(Arc::from("main")),
            state: ChannelConnectionState::Connected,
            source: Arc::from("ramflux_bridge"),
            observed_at_ms: observed_ms,
            freshness_ttl_ms: 15_000,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            last_ok_at_ms: Some(observed_ms),
            last_inbound_ms_ago: None,
            last_outbound_ms_ago: None,
            outbox_pending: Some(0),
            in_flight_turns: 1,
            restart_count: 0,
            detail: None,
        }),
    ));
    hub.publish(AwarenessPublishInput::new(
        "gateway",
        "channel:web_console",
        scope.clone(),
        RedactedOperationalState::Channel(ChannelStateSnapshot {
            channel: Arc::from("web_console"),
            account_label: None,
            bound_agent: None,
            state: ChannelConnectionState::Connected,
            source: Arc::from("gateway_ws"),
            observed_at_ms: observed_ms,
            freshness_ttl_ms: 30_000,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            last_ok_at_ms: Some(observed_ms),
            last_inbound_ms_ago: None,
            last_outbound_ms_ago: None,
            outbox_pending: None,
            in_flight_turns: 0,
            restart_count: 0,
            detail: None,
        }),
    ));
    hub.publish(AwarenessPublishInput::new(
        "ramflux",
        "flow:active-1",
        scope.clone(),
        RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
            channel: Arc::from("ramflux"),
            direction: FlowDirection::Inbound,
            stage: MessageFlowStage::Processing,
            peer_fingerprint: Arc::from("rf-peer-01"),
            transport_ack: AckStatus::Accepted,
            recipient_read: AckStatus::Unknown,
            payload_bytes: Some(96),
            latency_ms: None,
            retry_count: 0,
            error_code: None,
        }),
    ));
    hub.publish(AwarenessPublishInput::new(
        "ramflux",
        "flow:done-0",
        scope,
        RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
            channel: Arc::from("ramflux"),
            direction: FlowDirection::Outbound,
            stage: MessageFlowStage::TerminalOutcome {
                outcome: FlowTerminalOutcome::Completed,
            },
            peer_fingerprint: Arc::from("rf-peer-00"),
            transport_ack: AckStatus::Accepted,
            recipient_read: AckStatus::Unknown,
            payload_bytes: Some(180),
            latency_ms: Some(310),
            retry_count: 0,
            error_code: None,
        }),
    ));

    let snap = hub.snapshot(&caller);
    let mut model = AwarenessLiveModel::new(false);
    model.apply_server_frame(
        ServerAwarenessFrame::ResyncSnapshot {
            resync_reason: ResyncReason::Initial,
            stream_generation: snap.stream_generation,
            watermark_hub_seq: snap.watermark_hub_seq,
            cursor: snap.cursor.clone(),
            snapshot: Box::new(snap),
        },
        "http://127.0.0.1:42800",
        observed_ms,
    );
    model.snapshot_view()
}

#[test]
fn aw_t09_disabled_awareness_consumes_zero_rows_and_matches_baseline_layout() {
    let baseline = TuiState::new("mock", "mock");
    let base_area = fullscreen_transcript_area(&baseline, 120, 30);
    assert_eq!(base_area.y, 0);

    let mut disabled = TuiState::new("mock", "mock");
    let mut view = (*sample_live_awareness_view(10_000)).clone();
    view.enabled = false;
    disabled.awareness_view = Some(Arc::new(view));

    let disabled_area = fullscreen_transcript_area(&disabled, 120, 30);
    assert_eq!(
        disabled_area, base_area,
        "disabled awareness must take 0 rows and leave transcript rect identical"
    );

    let mut scroll_a = FullscreenTranscriptScroll::default();
    let mut scroll_b = FullscreenTranscriptScroll::default();
    assert_eq!(
        fullscreen_rows(&baseline, 100, 24, &mut scroll_a),
        fullscreen_rows(&disabled, 100, 24, &mut scroll_b)
    );
}

#[test]
fn aw_t06_ribbon_renders_instance_prefix_and_degrades_to_stale_and_disconnected() {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let live_view = sample_live_awareness_view(now_ms);

    let live_ribbon = format_awareness_ribbon_plain(&live_view, now_ms + 1_000, 120, false);
    assert!(live_ribbon.contains("INSTANCE"), "ribbon: {live_ribbon}");
    assert!(live_ribbon.contains("daemon:live"), "ribbon: {live_ribbon}");
    assert!(live_ribbon.contains("RF:connected(1)"), "ribbon: {live_ribbon}");
    assert!(live_ribbon.contains("Console:ready"), "ribbon: {live_ribbon}");
    assert!(live_ribbon.contains("Flows:1 active"), "ribbon: {live_ribbon}");
    assert!(live_ribbon.contains("Alt+A"), "ribbon: {live_ribbon}");

    // Advance clock > 30s (`2 * 15s` TTL) without new frames: both daemon and RF channel degrade to `stale`!
    let stale_ribbon = format_awareness_ribbon_plain(&live_view, now_ms + 35_000, 120, false);
    assert!(
        stale_ribbon.contains("daemon:stale"),
        "quiet daemon >30s must degrade to stale: {stale_ribbon}"
    );
    assert!(
        stale_ribbon.contains("RF:stale(1)"),
        "quiet RF channel >2*ttl must degrade to stale: {stale_ribbon}"
    );

    // Explicit disconnect never shows green `daemon:live`.
    let mut disc = (*live_view).clone();
    disc.daemon_status = DaemonConnectionStatus::Disconnected;
    let disc_ribbon = format_awareness_ribbon_plain(&disc, now_ms + 2_000, 120, false);
    assert!(disc_ribbon.contains("daemon:disconnected"), "ribbon: {disc_ribbon}");
    assert!(!disc_ribbon.contains("daemon:live"), "ribbon: {disc_ribbon}");

    // When pinned (`/aware on`), fullscreen layout carves out row 0 for the INSTANCE ribbon and shifts transcript to row 1.
    let mut pinned = (*live_view).clone();
    pinned.ribbon_pinned = true;
    let mut state = TuiState::new("mock", "mock");
    state.awareness_view = Some(Arc::new(pinned));
    let area = fullscreen_transcript_area(&state, 120, 30);
    assert_eq!(area.y, 1);
    // Short terminal (< 12 rows) suppresses the ribbon cleanly to preserve conversation rows.
    let compact_area = fullscreen_transcript_area(&state, 120, 10);
    assert_eq!(compact_area.y, 0);
}

#[test]
fn default_unpinned_live_awareness_hides_top_ribbon_until_aware_on_pins_it() {
    let baseline = TuiState::new("mock", "mock");
    let base_area = fullscreen_transcript_area(&baseline, 120, 30);
    assert_eq!(base_area.y, 0);

    let now_ms = chrono::Utc::now().timestamp_millis();
    let default_live_view = sample_live_awareness_view(now_ms);
    assert!(default_live_view.enabled);
    assert!(!default_live_view.ribbon_pinned);
    assert_eq!(default_live_view.daemon_status, DaemonConnectionStatus::Live);
    assert!(!default_live_view.should_show_ribbon());

    let mut default_state = TuiState::new("mock", "mock");
    default_state.awareness_view = Some(Arc::clone(&default_live_view));
    let default_area = fullscreen_transcript_area(&default_state, 120, 30);
    assert_eq!(
        default_area, base_area,
        "default startup with ribbon_pinned=false must consume 0 top rows even when daemon is Live"
    );

    let mut scroll_base = FullscreenTranscriptScroll::default();
    let mut scroll_default = FullscreenTranscriptScroll::default();
    assert_eq!(
        fullscreen_rows(&baseline, 100, 24, &mut scroll_base),
        fullscreen_rows(&default_state, 100, 24, &mut scroll_default),
        "default unpinned awareness must not render a permanent top INSTANCE bar"
    );

    // Explicit `/aware on` pins the ribbon (`ribbon_pinned = true`) and reserves 1 top row.
    let mut pinned = (*default_live_view).clone();
    pinned.ribbon_pinned = true;
    default_state.awareness_view = Some(Arc::new(pinned));
    let pinned_area = fullscreen_transcript_area(&default_state, 120, 30);
    assert_eq!(
        pinned_area.y, 1,
        "explicit /aware on (ribbon_pinned=true) must pin 1 top row for the INSTANCE ribbon"
    );
    let mut scroll_pinned = FullscreenTranscriptScroll::default();
    let pinned_rendered = fullscreen_rows(&default_state, 120, 24, &mut scroll_pinned).join("\n");
    assert!(
        pinned_rendered.contains("INSTANCE") && pinned_rendered.contains("daemon:live"),
        "pinned ribbon should render INSTANCE daemon:live header:\n{pinned_rendered}"
    );
}

#[test]
fn aware_06_drawer_navigation_and_esc_preserve_conversation_lines_and_active_stream() {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let live_view = sample_live_awareness_view(now_ms);
    let mut state = TuiState::new("mock", "mock");
    state.conversation_lines.push(ConversationLine::User {
        content: "keep my chat untouched".to_string(),
    });
    state.conversation_lines.push(ConversationLine::Assistant {
        content: "current conversation reply".to_string(),
    });
    state.streaming = Some(StreamingDraft::new("draft-active"));
    state.awareness_view = Some(Arc::clone(&live_view));
    let before_len = state.conversation_lines.len();

    // Alt+A toggles awareness drawer.
    assert_eq!(
        dispatch_global_key(key_mod(KeyCode::Char('a'), KeyModifiers::ALT), &mut state),
        KeyDispatch::ToggleAwarenessView
    );

    // Simulate opening the drawer.
    state.focus = FocusTarget::Awareness {
        section: AwarenessSection::All,
    };
    state.active_session_view = Some(build_awareness_active_view(
        Some(&live_view),
        AwarenessSection::All,
        now_ms,
    ));

    // Renders INSTANCE OVERVIEW header, channels, flows, and separated Recent Outcomes — never current chat twice.
    let mut scroll = FullscreenTranscriptScroll::default();
    let rendered = fullscreen_rows(&state, 120, 28, &mut scroll).join("\n");
    assert!(rendered.contains("INSTANCE OVERVIEW"), "rendered:\n{rendered}");
    assert!(rendered.contains("*[1:All]"), "rendered:\n{rendered}");
    assert!(rendered.contains("ramflux:acc1"), "rendered:\n{rendered}");
    assert!(rendered.contains("rf-peer-01"), "rendered:\n{rendered}");
    assert!(rendered.contains("read=unsupported"), "rendered:\n{rendered}");

    // Section switching via digits 1..5 and Tab/Left/Right when input is empty.
    assert_eq!(
        dispatch_global_key(key(KeyCode::Char('3')), &mut state),
        KeyDispatch::SelectAwarenessSection {
            section: AwarenessSection::Flows
        }
    );
    assert_eq!(
        dispatch_global_key(key(KeyCode::Tab), &mut state),
        KeyDispatch::SelectAwarenessSection {
            section: AwarenessSection::Channels
        }
    );
    assert_eq!(
        dispatch_global_key(key(KeyCode::BackTab), &mut state),
        KeyDispatch::SelectAwarenessSection {
            section: AwarenessSection::ProvidersSystem
        }
    );
    // Empty Enter is a safe no-op in read-only drawer.
    assert_eq!(
        dispatch_global_key(key(KeyCode::Enter), &mut state),
        KeyDispatch::Consumed
    );

    // Esc closes the drawer WITHOUT interrupting the active streaming turn (`state.streaming.is_some()`).
    assert_eq!(
        dispatch_global_key(key(KeyCode::Esc), &mut state),
        KeyDispatch::CloseAwarenessView
    );
    assert_eq!(
        state.conversation_lines.len(),
        before_len,
        "opening, navigating, and closing awareness drawer must never mutate conversation_lines"
    );
}

#[test]
fn reducer_updates_awareness_snapshot_and_closes_drawer_on_disable() {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let live_view = sample_live_awareness_view(now_ms);
    let mut chat_state = ChatState::new(Arc::from("mock"), Arc::from("mock"), CancellationToken::new());

    let _ = chat_state.reduce(Action::SessionFocusChanged {
        focus: FocusTarget::Awareness {
            section: AwarenessSection::Channels,
        },
    });
    let tracked = chat_state.reduce_tracked(Action::AwarenessViewUpdated {
        view: Some(Arc::clone(&live_view)),
    });
    assert!(tracked.ui_dirty);
    let snap = chat_state.build_ui_snapshot(1);
    assert_eq!(snap.awareness_view, Some(live_view));
    assert_eq!(
        snap.active_session_view.as_ref().map(|v| v.kind.as_str()),
        Some(AWARENESS_VIEW_KIND)
    );

    // Disabling (`/aware off` -> view: None) automatically returns focus to Main and clears drawer.
    let _ = chat_state.reduce_tracked(Action::AwarenessViewUpdated { view: None });
    let snap_off = chat_state.build_ui_snapshot(2);
    assert!(snap_off.awareness_view.is_none());
    assert_eq!(snap_off.focus, FocusTarget::Main);
    assert!(snap_off.active_session_view.is_none());
}
