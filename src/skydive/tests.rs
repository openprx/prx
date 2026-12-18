//! Deterministic state-machine & telemetry tests for `PRX-Skydive` edge control contracts.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::research::joint_regression::SixClocksBreakdown;

#[derive(Default)]
struct CountingDispatcher {
    dispatched: AtomicUsize,
}

impl CountingDispatcher {
    fn count(&self) -> usize {
        self.dispatched.load(Ordering::SeqCst)
    }
}

impl ControlDispatcher for CountingDispatcher {
    fn dispatch_synthetic_os_event(&self, action: &ProposedControlAction) -> Result<DispatchReceipt, DispatchError> {
        self.dispatched.fetch_add(1, Ordering::SeqCst);
        Ok(DispatchReceipt {
            action_id: action.action_id.clone(),
            dispatched_frame_rev: action.fence.expected_frame_rev,
            dispatch_ms: 1,
        })
    }
}

fn sample_tick(frame_rev: u64) -> StateTick {
    StateTick {
        frame_rev,
        audio_partial: Some("click submit".to_owned()),
        ax_tree_delta: Some("<Button id=\"submit\" />".to_owned()),
        dirty_tiles: vec![DirtyTileRef {
            x: 120,
            y: 340,
            width: 64,
            height: 32,
            tile_sha256: "a".repeat(64),
        }],
        six_clocks_t0_us: 1_000_000 + frame_rev * 16_666,
    }
}

fn sample_action(
    id: &str,
    risk: ActionRiskClass,
    expected_frame_rev: u64,
    max_staleness_ms: u32,
) -> ProposedControlAction {
    ProposedControlAction {
        action_id: id.to_owned(),
        summary: format!("action {id}"),
        risk_class: risk,
        fence: EnvelopeFence {
            expected_frame_rev,
            max_staleness_ms,
        },
        payload: json!({"click": [150, 355]}),
    }
}

#[test]
fn stale_frame_rev_and_staleness_timeout_are_rejected_fail_closed() {
    let dispatcher = CountingDispatcher::default();
    let mut ctrl = SkydiveSafetyController::new(ControlSafetyMode::Drive, PhysicalTakeoverDeadband::default());
    ctrl.ingest_tick(&sample_tick(10));

    // Stale frame_rev (9 != 10) must be rejected fail-closed without dispatching.
    let stale_rev = ctrl.submit_action(
        sample_action("a1", ActionRiskClass::BenignInteract, 9, 100),
        10,
        &dispatcher,
    );
    assert_eq!(
        stale_rev,
        ActionOutcome::RejectedStaleFence(FenceViolation::StaleFrameRevision {
            expected: 9,
            actual: 10,
        })
    );
    assert_eq!(dispatcher.count(), 0);

    // Exceeded max_staleness_ms (150ms > 100ms) must be rejected fail-closed.
    let stale_age = ctrl.submit_action(
        sample_action("a2", ActionRiskClass::BenignInteract, 10, 100),
        150,
        &dispatcher,
    );
    assert_eq!(
        stale_age,
        ActionOutcome::RejectedStaleFence(FenceViolation::StalenessExceeded {
            max_staleness_ms: 100,
            actual_age_ms: 150,
        })
    );
    assert_eq!(dispatcher.count(), 0);

    // Fresh matching frame_rev dispatches cleanly in Drive mode.
    let ok = ctrl.submit_action(
        sample_action("a3", ActionRiskClass::BenignInteract, 10, 100),
        12,
        &dispatcher,
    );
    assert!(matches!(ok, ActionOutcome::Dispatched(ref r) if r.action_id == "a3"));
    assert_eq!(dispatcher.count(), 1);
}

#[test]
fn destructive_actions_freeze_in_reviewing_and_forbid_model_or_mcp_self_confirm() {
    let dispatcher = CountingDispatcher::default();
    let mut ctrl = SkydiveSafetyController::new(ControlSafetyMode::Drive, PhysicalTakeoverDeadband::default());
    ctrl.ingest_tick(&sample_tick(42));

    let outcome = ctrl.submit_action(
        sample_action("del-1", ActionRiskClass::Destructive, 42, 500),
        5,
        &dispatcher,
    );
    assert_eq!(
        outcome,
        ActionOutcome::AwaitingHumanConfirm {
            action_id: "del-1".to_owned(),
        }
    );
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Reviewing);
    assert_eq!(ctrl.pending_review_action_id(), Some("del-1"));
    assert_eq!(dispatcher.count(), 0);

    // Model, MCP, and RemoteClient MUST be unable to mint a confirmation proof.
    for forbidden in [ActorOrigin::Model, ActorOrigin::Mcp, ActorOrigin::RemoteClient] {
        let err = HumanConfirmProof::issue_local_human("del-1", forbidden).expect_err("self-confirm must fail");
        assert_eq!(err, ConfirmRejected::SelfConfirmForbidden { actor: forbidden });
    }
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Reviewing);
    assert_eq!(dispatcher.count(), 0);

    // Only LocalHuman proof can confirm and dispatch.
    let proof = HumanConfirmProof::issue_local_human("del-1", ActorOrigin::LocalHuman).expect("human proof");
    let confirmed = ctrl
        .confirm_pending_action(&proof, ConfirmDecision::Approved, 20, &dispatcher)
        .expect("human confirm succeeds");
    assert!(matches!(confirmed, ActionOutcome::Dispatched(ref r) if r.action_id == "del-1"));
    assert_eq!(dispatcher.count(), 1);
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Observing);
}

#[test]
fn physical_takeover_deadband_and_immediate_pause_block_dispatch() {
    let dispatcher = CountingDispatcher::default();
    let mut ctrl = SkydiveSafetyController::new(
        ControlSafetyMode::Drive,
        PhysicalTakeoverDeadband {
            min_pointer_delta_px: 12,
            debounce_ms: 40,
        },
    );
    ctrl.ingest_tick(&sample_tick(5));

    // Sub-deadband pointer jitter does NOT pause control.
    assert!(!ctrl.on_physical_input(PhysicalInputEvent::PointerMove {
        delta_px: 4,
        timestamp_ms: 1000,
    }));
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Observing);

    // Physical mouse movement past deadband immediately transitions to Paused.
    assert!(ctrl.on_physical_input(PhysicalInputEvent::PointerMove {
        delta_px: 25,
        timestamp_ms: 1050,
    }));
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Paused);

    // Submitted actions while Paused are blocked without dispatching.
    let blocked = ctrl.submit_action(
        sample_action("p1", ActionRiskClass::BenignInteract, 5, 200),
        10,
        &dispatcher,
    );
    assert_eq!(blocked, ActionOutcome::BlockedPhysicalTakeover);
    assert_eq!(dispatcher.count(), 0);

    // Model cannot resume; only LocalHuman can resume.
    assert!(ctrl.resume_after_takeover(ActorOrigin::Model).is_err());
    ctrl.resume_after_takeover(ActorOrigin::LocalHuman)
        .expect("human resumes");
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Observing);

    // Physical key press also transitions immediately to Paused and clears any pending review.
    let _ = ctrl.submit_action(
        sample_action("d2", ActionRiskClass::Destructive, 5, 200),
        10,
        &dispatcher,
    );
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Reviewing);
    assert!(ctrl.on_physical_input(PhysicalInputEvent::KeyPress {
        key_code: 53,
        timestamp_ms: 1200,
    }));
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Paused);
    assert_eq!(ctrl.pending_review_action_id(), None);
}

#[test]
fn instant_kill_switch_halts_within_15ms_and_latches_until_human_reset() {
    let dispatcher = CountingDispatcher::default();
    let mut ctrl = SkydiveSafetyController::new(ControlSafetyMode::Drive, PhysicalTakeoverDeadband::default());
    ctrl.ingest_tick(&sample_tick(7));
    let _ = ctrl.submit_action(
        sample_action("kill-target", ActionRiskClass::Destructive, 7, 200),
        5,
        &dispatcher,
    );

    let receipt = ctrl.trigger_kill_switch(ActorOrigin::LocalHuman);
    assert!(receipt.within_budget, "kill switch exceeded 15ms budget: {receipt:?}");
    assert_eq!(receipt.cancelled_pending_action_id.as_deref(), Some("kill-target"));
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Killed);

    let blocked = ctrl.submit_action(
        sample_action("after-kill", ActionRiskClass::BenignInteract, 7, 200),
        5,
        &dispatcher,
    );
    assert_eq!(blocked, ActionOutcome::BlockedKillSwitch);
    assert_eq!(dispatcher.count(), 0);

    // Model/MCP cannot reset kill switch.
    assert!(ctrl.reset_kill_switch(ActorOrigin::Model).is_err());
    assert!(ctrl.reset_kill_switch(ActorOrigin::Mcp).is_err());
    ctrl.reset_kill_switch(ActorOrigin::LocalHuman)
        .expect("human resets kill switch");
    assert_eq!(ctrl.state(), SkydiveRuntimeState::Observing);
}

#[test]
fn dry_run_and_guide_modes_never_dispatch_synthetic_os_events() {
    let dispatcher = CountingDispatcher::default();
    for mode in [ControlSafetyMode::DryRun, ControlSafetyMode::Guide] {
        let mut ctrl = SkydiveSafetyController::new(mode, PhysicalTakeoverDeadband::default());
        ctrl.ingest_tick(&sample_tick(1));
        for risk in [
            ActionRiskClass::ReadOnly,
            ActionRiskClass::BenignInteract,
            ActionRiskClass::Destructive,
        ] {
            let outcome = ctrl.submit_action(sample_action("sim", risk, 1, 500), 5, &dispatcher);
            assert_eq!(
                outcome,
                ActionOutcome::SimulatedOnly {
                    mode,
                    action_id: "sim".to_owned(),
                }
            );
        }
    }
    assert_eq!(dispatcher.count(), 0, "DryRun and Guide must never dispatch OS events");
}

#[test]
fn six_clocks_telemetry_jsonl_logger_round_trips_and_aggregates_replay() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let logger = SixClocksTelemetryLogger::new(tmp.path().join("six_clocks.jsonl"));

    let s1 = SixClocksSample::from_breakdown(
        1,
        SixClocksBreakdown {
            observation_ms: 4.0,
            transport_ms: 1.0,
            inference_ms: 8.0,
            dispatch_ms: 1.0,
            app_response_ms: 10.0,
            feedback_ms: 2.0,
        },
    )
    .expect("s1");
    let s2 = SixClocksSample::from_breakdown(
        2,
        SixClocksBreakdown {
            observation_ms: 6.0,
            transport_ms: 3.0,
            inference_ms: 12.0,
            dispatch_ms: 2.0,
            app_response_ms: 14.0,
            feedback_ms: 3.0,
        },
    )
    .expect("s2");
    logger.append(&s1).expect("append s1");
    logger.append(&s2).expect("append s2");

    let replayed = logger.read_all().expect("read_all");
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed.first().map(|r| r.frame_rev), Some(1));
    assert_eq!(replayed.get(1).map(|r| r.frame_rev), Some(2));

    let summary = logger.replay_summary().expect("replay summary");
    assert_eq!(summary.count, 2);
    assert!((summary.total_p50_ms - 26.0).abs() < 1e-6);
    assert!((summary.total_max_ms - 40.0).abs() < 1e-6);
    assert!((summary.mean_breakdown.observation_ms - 5.0).abs() < 1e-6);
    assert!((summary.mean_breakdown.inference_ms - 10.0).abs() < 1e-6);
}
