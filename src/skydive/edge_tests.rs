#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use std::io::Cursor;

use serde_json::{Value, json};

use crate::research::BASELINE_CONTEXT_TOKENS;
use crate::skydive::aura_protocol::{
    AuraEnvelope, AuraFramePayload, AuraProtocolError, CompanionClientKind, CompanionScope, CompanionSessionState,
    OverlayAnnotation, SCHEMA_AURA_COMPANION_V1, SixClocksMicros, build_prx_context_sync_message,
    format_aura_mobile_session_key, validate_companion_session_key,
};
use crate::skydive::contracts::{ActionRiskClass, ActorOrigin, ControlSafetyMode};
use crate::skydive::mcp_bridge::{AuditOnlyDispatcher, SkydiveEdgeSession, serve_stdio_loop};
use crate::skydive::perception::{
    AxElementNode, AxPrivacyFilter, AxTreeDelta, AxTreeSnapshot, DirtyTileConfig, DirtyTileTracker, MobileViewNode,
    PerceptionPipeline, PerceptionPrivacyError, RawTileFrame, SECURE_INPUT_REDACTED_PLACEHOLDER, ScreenRect,
};
use crate::skydive::safety::{ConfirmDecision, SkydiveRuntimeState};

fn sample_snapshot(frame_rev: u64, app_bundle_id: &str, window_title: &str) -> AxTreeSnapshot {
    AxTreeSnapshot {
        frame_rev,
        app_bundle_id: app_bundle_id.to_owned(),
        app_name: "DemoApp".to_owned(),
        window_title: window_title.to_owned(),
        focused_element_id: Some("field_pw".to_owned()),
        elements: vec![
            AxElementNode {
                element_id: "btn_save".to_owned(),
                role: "AXButton".to_owned(),
                subrole: None,
                title: Some("Save".to_owned()),
                label: Some("Save document".to_owned()),
                value_preview: None,
                bounds: Some(ScreenRect {
                    x: 10,
                    y: 20,
                    width: 80,
                    height: 30,
                }),
                enabled: true,
                focused: false,
                secure_input: false,
            },
            AxElementNode {
                element_id: "field_pw".to_owned(),
                role: "AXSecureTextField".to_owned(),
                subrole: None,
                title: Some("Master Password".to_owned()),
                label: Some("Password".to_owned()),
                value_preview: Some("super-secret-value".to_owned()),
                bounds: None,
                enabled: true,
                focused: true,
                secure_input: true,
            },
        ],
        captured_at_us: 1_000_000,
    }
}

#[test]
fn privacy_filter_blocks_excluded_apps_and_redacts_secure_fields() {
    let filter = AxPrivacyFilter::default();

    let blocked = sample_snapshot(1, "com.1password.1password", "Vault");
    let err = filter
        .sanitize(&blocked)
        .expect_err("test: excluded password manager must be rejected fail-closed");
    assert!(matches!(err, PerceptionPrivacyError::ExcludedApp { .. }));

    let allowed = sample_snapshot(1, "com.example.editor", "Notes");
    let sanitized = filter.sanitize(&allowed).expect("test: non-excluded app passes");
    assert_eq!(sanitized.redacted_secure_count, 1);
    let pw_node = sanitized
        .snapshot
        .elements
        .iter()
        .find(|n| n.element_id == "field_pw")
        .expect("test: secure node preserved structurally");
    assert_eq!(pw_node.title, None);
    assert_eq!(pw_node.label, None);
    assert_eq!(
        pw_node.value_preview.as_deref(),
        Some(SECURE_INPUT_REDACTED_PLACEHOLDER)
    );
    assert!(pw_node.secure_input);
}

#[test]
fn mobile_view_node_strips_password_text() {
    let mobile = MobileViewNode {
        node_id: "n-1".to_owned(),
        class_name: "android.widget.EditText".to_owned(),
        resource_id: Some("com.app:id/pin".to_owned()),
        content_desc: Some("PIN input".to_owned()),
        text: Some("998877".to_owned()),
        clickable: true,
        password: true,
        bounds: None,
    };
    let ax = mobile.into_sanitized_ax_node();
    assert!(ax.secure_input);
    assert_eq!(ax.title, None);
    assert_eq!(ax.label, None);
    assert_eq!(ax.value_preview.as_deref(), Some(SECURE_INPUT_REDACTED_PLACEHOLDER));
}

#[test]
fn dirty_tile_tracker_and_perception_pipeline_emit_minimal_deltas() {
    let mut tracker = DirtyTileTracker::new(DirtyTileConfig { max_tiles_per_frame: 2 });
    let t0 = RawTileFrame {
        x: 0,
        y: 0,
        width: 16,
        height: 16,
        pixels: b"tile-a-v1",
    };
    let t1 = RawTileFrame {
        x: 16,
        y: 0,
        width: 16,
        height: 16,
        pixels: b"tile-b-v1",
    };
    let first = tracker.diff_tiles(&[t0.clone(), t1.clone()]);
    assert_eq!(first.len(), 2);

    // Same pixels produce zero dirty tiles.
    let second = tracker.diff_tiles(&[t0.clone(), t1]);
    assert!(second.is_empty());

    // Changing only t1 emits exactly 1 dirty tile.
    let t1_mod = RawTileFrame {
        x: 16,
        y: 0,
        width: 16,
        height: 16,
        pixels: b"tile-b-v2",
    };
    let third = tracker.diff_tiles(&[t0, t1_mod]);
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].x, 16);

    // PerceptionPipeline monotonic frame_rev and AxTreeDelta computation.
    let mut pipeline = PerceptionPipeline::new(AxPrivacyFilter::default(), DirtyTileConfig::default());
    let s1 = sample_snapshot(1, "com.example.editor", "Doc 1");
    let (tick1, delta1, redacted1) = pipeline
        .ingest_observation(&s1, &[], Some("open doc".to_owned()), 10_000)
        .expect("test: first tick");
    assert_eq!(tick1.frame_rev, 1);
    assert_eq!(redacted1, 1);
    assert!(delta1.window_changed);
    assert_eq!(delta1.added.len(), 2);

    let s2 = sample_snapshot(1, "com.example.editor", "Doc 1");
    let (tick2, delta2, _) = pipeline
        .ingest_observation(&s2, &[], None, 20_000)
        .expect("test: second tick");
    assert_eq!(tick2.frame_rev, 2);
    assert!(delta2.is_empty());
    let delta_direct = AxTreeDelta::compute(Some(&s1), &s2);
    assert!(delta_direct.is_empty());
}

#[test]
fn aura_companion_v1_session_key_state_machine_and_envelope_validation() {
    let key = format_aura_mobile_session_key("iphone-16", "conv_42").expect("test: valid aura key");
    assert_eq!(key, "aura_mobile_iphone-16_conv_42");
    validate_companion_session_key(&key).expect("test: validates");
    assert!(validate_companion_session_key("console-reserved-1").is_err());
    assert!(validate_companion_session_key("short").is_err());

    // Safety transitions: Paused / EmergencyStopped cannot jump straight to ExecutingAction.
    assert!(!CompanionSessionState::EmergencyStopped.can_transition_to(CompanionSessionState::ExecutingAction));
    assert!(!CompanionSessionState::Paused.can_transition_to(CompanionSessionState::ExecutingAction));
    assert!(CompanionSessionState::EmergencyStopped.can_transition_to(CompanionSessionState::Listening));
    assert_eq!(
        CompanionSessionState::Paused.to_skydive_state(),
        SkydiveRuntimeState::Paused
    );
    assert_eq!(
        CompanionSessionState::EmergencyStopped.to_skydive_state(),
        SkydiveRuntimeState::Killed
    );

    // 1M baseline context enforced on SessionHandshake.
    let bad_hs = AuraEnvelope {
        schema: SCHEMA_AURA_COMPANION_V1.to_owned(),
        session_key: key.clone(),
        client_kind: CompanionClientKind::Ios,
        frame_rev: 1,
        sent_at_us: 1000,
        payload: AuraFramePayload::SessionHandshake {
            device_id: "iphone-16".to_owned(),
            scopes: vec![CompanionScope::Voice, CompanionScope::SkydiveObserve],
            safety_mode: ControlSafetyMode::DryRun,
            baseline_context_tokens: 32_768,
        },
    };
    assert!(matches!(
        bad_hs.validate(),
        Err(AuraProtocolError::ContextBaselineTooLow { .. })
    ));

    let good_hs = AuraEnvelope {
        payload: AuraFramePayload::SessionHandshake {
            device_id: "iphone-16".to_owned(),
            scopes: vec![CompanionScope::Voice, CompanionScope::SkydiveObserve],
            safety_mode: ControlSafetyMode::DryRun,
            baseline_context_tokens: BASELINE_CONTEXT_TOKENS,
        },
        ..bad_hs
    };
    good_hs.validate().expect("test: 1M baseline handshake valid");

    // Overlay without capture exclusion rejected fail-closed.
    let bad_overlay = AuraEnvelope {
        schema: SCHEMA_AURA_COMPANION_V1.to_owned(),
        session_key: key.clone(),
        client_kind: CompanionClientKind::Desktop,
        frame_rev: 2,
        sent_at_us: 2000,
        payload: AuraFramePayload::OverlayAnnotate {
            annotations: vec![OverlayAnnotation {
                annotation_id: "ov-1".to_owned(),
                x: 10,
                y: 20,
                width: 100,
                height: 40,
                label: "Save".to_owned(),
                style: "highlight".to_owned(),
                ttl_ms: 1000,
            }],
            exclude_from_capture: false,
        },
    };
    assert!(matches!(
        bad_overlay.validate(),
        Err(AuraProtocolError::OverlayCaptureExclusionRequired)
    ));

    // ConfirmResponse with non-LocalHuman origin rejected fail-closed.
    let bad_confirm = AuraEnvelope {
        schema: SCHEMA_AURA_COMPANION_V1.to_owned(),
        session_key: key,
        client_kind: CompanionClientKind::Ios,
        frame_rev: 3,
        sent_at_us: 3000,
        payload: AuraFramePayload::ConfirmResponse {
            action_id: "act-del".to_owned(),
            confirm_nonce: "nonce-1".to_owned(),
            decision: ConfirmDecision::Approved,
            origin: ActorOrigin::RemoteClient,
        },
    };
    assert!(matches!(bad_confirm.validate(), Err(AuraProtocolError::Confirm(_))));

    // SixClocksMicros -> ms conversion & context sync formatter.
    let sc = SixClocksMicros {
        observation_us: 4_100,
        transport_us: 1_500,
        inference_us: 7_200,
        dispatch_us: 1_100,
        app_response_us: 9_000,
        feedback_us: 2_100,
    };
    assert_eq!(sc.total_us(), 25_000);
    let ms = sc.to_breakdown_ms();
    assert!((ms.total_ms() - 25.0).abs() < 1e-9);
    let msg = build_prx_context_sync_message(
        CompanionClientKind::Ios,
        7,
        "Terminal",
        "zsh",
        "User asked to run tests",
        Some(sc),
    );
    assert!(msg.contains("client=ios"));
    assert!(msg.contains("frame_rev=7"));
    assert!(msg.contains("obs=4100us"));
}

#[test]
fn skydive_stdio_mcp_bridge_enforces_fence_confirm_lock_and_kill_switch() {
    let mut session = SkydiveEdgeSession::new(ControlSafetyMode::Drive, None, Box::new(AuditOnlyDispatcher));

    let snap = sample_snapshot(5, "com.example.editor", "Spec");
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "desktop_observe", "arguments": {"snapshot": snap, "six_clocks_t0_us": 5000}}
        }),
        // Stale frame_rev=4 must be rejected by EnvelopeFence.
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "desktop_act",
                "arguments": {
                    "action_id": "act-stale",
                    "risk_class": "benign_interact",
                    "expected_frame_rev": 4,
                    "max_staleness_ms": 200
                }
            }
        }),
        // Destructive action at current frame_rev=5 freezes in Reviewing (AwaitingHumanConfirm).
        json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "desktop_act",
                "arguments": {
                    "action_id": "act-delete-db",
                    "risk_class": "destructive",
                    "expected_frame_rev": 5,
                    "max_staleness_ms": 500
                }
            }
        }),
        // Trigger kill switch via session_stop.
        json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {"name": "session_stop", "arguments": {}}
        }),
        // MCP caller attempting session_resume MUST fail closed (ActorOrigin::Mcp forbidden).
        json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "session_resume", "arguments": {}}
        }),
    ];

    let input = lines.iter().map(|v| format!("{v}\n")).collect::<Vec<_>>().join("");
    let mut reader = Cursor::new(input.into_bytes());
    let mut output = Vec::new();
    serve_stdio_loop(&mut session, &mut reader, &mut output).expect("test: stdio MCP loop");

    let out_str = String::from_utf8(output).expect("test: utf8 output");
    let responses: Vec<Value> = out_str
        .lines()
        .map(|l| serde_json::from_str(l).expect("test: jsonrpc line"))
        .collect();
    assert_eq!(responses.len(), 7);

    // 1. initialize
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "prx-skydive-mcp");
    // 2. tools/list has 6 tools
    assert_eq!(responses[1]["result"]["tools"].as_array().expect("tools").len(), 6);
    // 3. desktop_observe redacted 1 secure field and set frame_rev=5
    let obs_body: Value =
        serde_json::from_str(responses[2]["result"]["content"][0]["text"].as_str().expect("text")).expect("obs");
    assert_eq!(obs_body["frame_rev"], 5);
    assert_eq!(obs_body["redacted_secure_fields"], 1);
    // 4. stale action rejected
    let stale_body: Value =
        serde_json::from_str(responses[3]["result"]["content"][0]["text"].as_str().expect("text")).expect("stale");
    assert_eq!(stale_body["outcome"], "rejected_stale_fence");
    // 5. destructive action awaiting local human confirm
    let dest_body: Value =
        serde_json::from_str(responses[4]["result"]["content"][0]["text"].as_str().expect("text")).expect("dest");
    assert_eq!(dest_body["outcome"], "awaiting_human_confirm");
    assert_eq!(dest_body["requires_local_human"], true);
    // 6. kill switch engaged within budget
    let stop_body: Value =
        serde_json::from_str(responses[5]["result"]["content"][0]["text"].as_str().expect("text")).expect("stop");
    assert_eq!(stop_body["stopped"], true);
    assert_eq!(stop_body["receipt"]["within_budget"], true);
    // 7. MCP session_resume refused fail-closed
    assert_eq!(responses[6]["result"]["isError"], true);
    assert!(
        responses[6]["result"]["content"][0]["text"]
            .as_str()
            .expect("err text")
            .contains("self-confirm forbidden")
    );
    assert_eq!(session.controller().state(), SkydiveRuntimeState::Killed);
    assert_eq!(ActionRiskClass::Destructive, ActionRiskClass::Destructive);
}

#[test]
fn skydive_mcp_enforces_1m_context_baseline_and_hud_capture_exclusion() {
    let mut session = SkydiveEdgeSession::new(ControlSafetyMode::Drive, None, Box::new(AuditOnlyDispatcher));

    // Sub-1M baseline on MCP initialize must fail closed with JSON-RPC -32602.
    let bad_init = session
        .handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "baseline_context_tokens": 32_768 }
        }))
        .expect("test: initialize response");
    assert_eq!(bad_init["error"]["code"], -32602);

    // 1M baseline succeeds and advertises aura-companion/v1 capability.
    let ok_init = session
        .handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": { "baseline_context_tokens": BASELINE_CONTEXT_TOKENS }
        }))
        .expect("test: initialize response");
    assert_eq!(
        ok_init["result"]["capabilities"]["experimental"][SCHEMA_AURA_COMPANION_V1]["baseline_context_tokens"],
        BASELINE_CONTEXT_TOKENS
    );

    // HUD overlay with exclude_from_capture=false must be rejected fail-closed.
    let bad_overlay = session
        .handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "overlay_annotate",
                "arguments": {
                    "exclude_from_capture": false,
                    "annotations": []
                }
            }
        }))
        .expect("test: overlay response");
    assert_eq!(bad_overlay["result"]["isError"], true);

    // Valid aura-companion/v1 handshake envelope accepted through desktop_observe.
    let hs_resp = session
        .handle_jsonrpc_message(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "desktop_observe",
                "arguments": {
                    "aura_envelope": {
                        "schema": SCHEMA_AURA_COMPANION_V1,
                        "session_key": "aura_mobile_ios1_conv9",
                        "client_kind": "ios",
                        "frame_rev": 1,
                        "sent_at_us": 1000,
                        "payload": {
                            "kind": "session_handshake",
                            "device_id": "ios1",
                            "scopes": ["voice", "skydive_observe"],
                            "safety_mode": "drive",
                            "baseline_context_tokens": BASELINE_CONTEXT_TOKENS
                        }
                    }
                }
            }
        }))
        .expect("test: handshake envelope response");
    assert_eq!(hs_resp["result"]["isError"], false);
    let body: Value =
        serde_json::from_str(hs_resp["result"]["content"][0]["text"].as_str().expect("text")).expect("json");
    assert_eq!(body["handshake_ok"], true);
    assert_eq!(body["baseline_context_tokens"], BASELINE_CONTEXT_TOKENS);
}

#[test]
fn tv_tcp_v1_header_codec_and_frame_round_trip() {
    use crate::skydive::tv_tcp::{TV_TCP_VERSION, TvTcpFrame, TvTcpFrameKind, TvTcpHeader};

    // Verify exact 24-byte wire encoding matching live tensvode `SessionReady` header.
    let hdr = TvTcpHeader {
        version: TV_TCP_VERSION,
        kind: TvTcpFrameKind::SessionReady,
        flags: 0,
        codec_id: 0,
        track_id: 0,
        seq: 1,
        payload_len: 0x01d7,
        timestamp_us: 0,
    };
    let encoded = hdr.encode();
    assert_eq!(hex::encode(encoded), "545601020000000000000001000001d70000000000000000");
    let decoded = TvTcpHeader::decode(&encoded).expect("test: decode header");
    assert_eq!(decoded, hdr);

    // Invalid magic rejected fail-closed.
    let mut bad = encoded;
    bad[0] = b'X';
    assert!(TvTcpHeader::decode(&bad).is_err());

    // Round-trip StateTick (0x11) -> JevPreJudge (0x12) -> ActionStreamLine (0x13) frames.
    let mut wire = Vec::new();
    TvTcpFrame::write_to(
        &mut wire,
        TvTcpFrameKind::StateTick,
        2,
        1_000_000,
        &json!({"frame_rev": 10, "zone_c_reset": true}),
    )
    .expect("test: write StateTick");
    TvTcpFrame::write_to(
        &mut wire,
        TvTcpFrameKind::JevPreJudge,
        3,
        1_000_500,
        &json!({"frame_rev": 10, "best_index": 0, "confidence": 0.91}),
    )
    .expect("test: write JevPreJudge");
    TvTcpFrame::write_to(
        &mut wire,
        TvTcpFrameKind::ActionStreamLine,
        4,
        1_000_600,
        &json!({"frame_rev": 10, "line": "ACT click:btn_save conf=0.910"}),
    )
    .expect("test: write ActionStreamLine");

    let mut cursor = Cursor::new(wire);
    let f1 = TvTcpFrame::read_from(&mut cursor).expect("test: read StateTick");
    let f2 = TvTcpFrame::read_from(&mut cursor).expect("test: read JevPreJudge");
    let f3 = TvTcpFrame::read_from(&mut cursor).expect("test: read ActionStreamLine");
    assert_eq!(f1.header.kind, TvTcpFrameKind::StateTick);
    assert_eq!(f2.header.kind, TvTcpFrameKind::JevPreJudge);
    assert_eq!(f3.header.kind, TvTcpFrameKind::ActionStreamLine);
    assert_eq!(f3.payload["line"], "ACT click:btn_save conf=0.910");
}
