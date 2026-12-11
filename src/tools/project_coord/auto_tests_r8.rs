#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use serde_json::{Value, json};

use super::auto_tests_a::setup_auto_coord_env;
use crate::security::AutonomyLevel;
use crate::tools::Tool;

#[tokio::test]
async fn r8_w2_d1_d2_monotonic_dependency_readiness_across_deliver_and_qa_pipeline() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        assert!(
            coord
                .execute(json!({
                    "action": "task_register",
                    "tasks": [
                        { "task_id": "t01", "name": "Upstream Task" },
                        { "task_id": "t02", "name": "Downstream Task", "depends_on": ["t01"] }
                    ]
                }))
                .await
                .unwrap()
                .success
        );

        let c1 = coord
            .execute(json!({ "action": "task_claim", "task_id": "t01", "controller_id": "dev-1" }))
            .await
            .unwrap();
        let ep1 = serde_json::from_str::<Value>(&c1.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();
        let run1 = serde_json::from_str::<Value>(&c1.output).unwrap()["task"]["current_run_id"]
            .as_str()
            .unwrap()
            .to_string();

        assert!(
            coord
                .execute(json!({
                    "action": "task_complete",
                    "task_id": "t01",
                    "lease_epoch": ep1,
                    "verification_mode": "real_runtime",
                    "summary": "done"
                }))
                .await
                .unwrap()
                .success
        );

        // Downstream t02 is ready after task_complete.
        let rec_after_complete = coord.execute(json!({ "action": "task_reconcile" })).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&rec_after_complete.output).unwrap()["ready_tasks"],
            json!(["t02"])
        );

        // W2-D1: task_deliver on t01 MUST NOT regress t02 back to dependencies_unmet!
        let del = coord
            .execute(json!({
                "action": "task_deliver",
                "task_id": "t01",
                "run_id": run1,
                "lease_epoch": ep1 + 1,
                "dev_actor": "dev-1",
                "artifact_path": "reports/t01.json",
                "evidence_json": { "ok": true }
            }))
            .await
            .unwrap();
        assert!(del.success, "{:?}", del.error);

        let rec_after_deliver = coord.execute(json!({ "action": "task_reconcile" })).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&rec_after_deliver.output).unwrap()["ready_tasks"],
            json!(["t02"])
        );

        // Claiming t02 after t01 deliver must succeed (zero regression).
        let claim_t02 = coord
            .execute(json!({ "action": "task_claim", "task_id": "t02", "controller_id": "dev-2" }))
            .await
            .unwrap();
        assert!(claim_t02.success, "t02 claim regressed: {:?}", claim_t02.error);

        // W2-D2: qa_evaluate inherits persisted verification_mode and closes t01 cleanly.
        let qa = coord
            .execute(json!({
                "action": "qa_evaluate",
                "task_id": "t01",
                "run_id": run1,
                "qa_actor": "qa-independent",
                "verdict": "passed"
            }))
            .await
            .unwrap();
        assert!(qa.success, "W2-D2 qa_evaluate stalled: {:?}", qa.error);
        assert_eq!(
            serde_json::from_str::<Value>(&qa.output).unwrap()["task"]["status"],
            "completed"
        );
    })
    .await;
}

#[tokio::test]
async fn r8_w2_d5_d4_stale_run_fenced_and_uncertain_marked_pending_verification() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        assert!(
            coord
                .execute(json!({
                    "action": "task_register",
                    "tasks": [
                        { "task_id": "s01", "name": "Accepted Record", "qa_mode_required": "mock_allowed" },
                        { "task_id": "u01", "name": "Uncertain Record", "qa_mode_required": "mock_allowed" }
                    ]
                }))
                .await
                .unwrap()
                .success
        );

        let cs = coord
            .execute(json!({ "action": "task_claim", "task_id": "s01", "run_id": "run-1", "controller_id": "dev-a" }))
            .await
            .unwrap();
        let eps = serde_json::from_str::<Value>(&cs.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();
        let dels = coord
            .execute(json!({
                "action": "task_deliver",
                "task_id": "s01",
                "run_id": "run-1",
                "lease_epoch": eps,
                "dev_actor": "dev-a",
                "verification_mode": "mock_only",
                "artifact_path": "reports/s01.json",
                "evidence_json": { "checks": 5 },
                "summary": "accepted-output-v1"
            }))
            .await
            .unwrap();
        assert!(dels.success);
        let qas = coord
            .execute(json!({
                "action": "qa_evaluate",
                "task_id": "s01",
                "run_id": "run-1",
                "qa_actor": "qa-b",
                "verdict": "passed"
            }))
            .await
            .unwrap();
        assert!(qas.success);
        let accepted_ep = serde_json::from_str::<Value>(&qas.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();

        // W2-D5: Stale run-0 at current accepted_ep MUST be rejected without overwriting current_run_id or status!
        let stale_del = coord
            .execute(json!({
                "action": "task_deliver",
                "task_id": "s01",
                "run_id": "run-0",
                "lease_epoch": accepted_ep,
                "dev_actor": "dev-a",
                "summary": "STALE-OVERWRITE"
            }))
            .await
            .unwrap();
        assert!(!stale_del.success);
        let s01_task = &serde_json::from_str::<Value>(&stale_del.output).unwrap()["task"];
        assert_eq!(s01_task["status"], "completed");
        assert_eq!(s01_task["lifecycle_stage"], "accepted");
        assert_eq!(s01_task["current_run_id"], "run-1");
        assert_ne!(s01_task["last_output"], "STALE-OVERWRITE");

        // W2-D4: Uncertain delivery places u01 in pending_verification and surfaces in reconcile.
        let cu = coord
            .execute(json!({ "action": "task_claim", "task_id": "u01", "run_id": "run-u1", "controller_id": "dev-a" }))
            .await
            .unwrap();
        let epu = serde_json::from_str::<Value>(&cu.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();
        let delu = coord
            .execute(json!({
                "action": "task_deliver",
                "task_id": "u01",
                "run_id": "run-u1",
                "lease_epoch": epu,
                "dev_actor": "dev-a",
                "test_result": "uncertain",
                "summary": "network drop mid-verification"
            }))
            .await
            .unwrap();
        assert!(delu.success);
        assert_eq!(
            serde_json::from_str::<Value>(&delu.output).unwrap()["task"]["status"],
            "pending_verification"
        );
        let rec = coord.execute(json!({ "action": "task_reconcile" })).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&rec.output).unwrap()["pending_verification_tasks"],
            json!(["u01"])
        );

        // OBS-W2-R10-2: Conflicting verdict (`failed`) on already-accepted task `s01` MUST be rejected
        // rather than silently absorbed by accepted-receipt deduplication!
        let conflict_qa = coord
            .execute(json!({
                "action": "qa_evaluate",
                "task_id": "s01",
                "run_id": "run-1",
                "lease_epoch": accepted_ep,
                "qa_actor": "qa-b",
                "verification_mode": "real_runtime",
                "verdict": "failed",
                "evidence_json": "{\"late_failure\":true}"
            }))
            .await
            .unwrap();
        assert!(
            !conflict_qa.success,
            "conflicting failed verdict on accepted task must be rejected: {}",
            conflict_qa.output
        );

        // OBS-W2-R10-3: Resolving `pending_verification` via `task_verify_state(authorize_retry)` clears stale `qa_verdict='uncertain'`.
        let ver_u = coord
            .execute(json!({
                "action": "task_verify_state",
                "task_id": "u01",
                "resolution": "authorize_retry",
                "evidence_fingerprint": "fp-r11-retry-01",
                "summary": "verified safe to retry"
            }))
            .await
            .unwrap();
        assert!(ver_u.success, "task_verify_state failed: {:?}", ver_u.error);
        let ver_task = &serde_json::from_str::<Value>(&ver_u.output).unwrap()["task"];
        assert!(
            ver_task["qa_verdict"].is_null(),
            "stale uncertain qa_verdict must be cleared on authorize_retry: {ver_task}"
        );
    })
    .await;
}

#[tokio::test]
async fn r8_w2_d6_d3_d7_and_a06_classifier_notices_cancel_guard_and_real_binaries() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        // W2-D6: All R8 probe vocabularies classify deterministically without silent real_failure fallback.
        let probes = [
            (Some("permission_or_scope"), Some("permission_denied"), None, "capability_unavailable"),
            (Some("permission_or_scope"), None, None, "capability_unavailable"),
            (None, Some("EACCES"), None, "capability_unavailable"),
            (None, Some("scope_denied"), None, "capability_unavailable"),
            (None, Some("capability_missing"), None, "capability_unavailable"),
            (None, Some("tool_missing"), None, "capability_unavailable"),
            (Some("human_decision"), None, None, "human_decision_required"),
            (None, Some("awaiting_human_decision"), None, "human_decision_required"),
            (None, Some("human_decision"), None, "human_decision_required"),
            (None, Some("decision_required"), None, "human_decision_required"),
            (Some("missing_dep"), None, None, "dependency_missing"),
            (Some("logic_or_test_failure"), Some("test_failed"), Some(1), "real_failure"),
            (Some("resource_wait"), Some("exit75"), Some(75), "not_executed"),
        ];
        for (bc, ec, code, expected) in probes {
            let res = coord
                .execute(json!({
                    "action": "task_classify_outcome",
                    "blocker_class": bc,
                    "error_code": ec,
                    "exit_code": code
                }))
                .await
                .unwrap();
            let val: Value = serde_json::from_str(&res.output).unwrap();
            assert_eq!(val["classification"]["blocked"], expected, "probe bc={bc:?} ec={ec:?}");
            assert_eq!(val["fallback_used"], false, "probe bc={bc:?} ec={ec:?} must not use fallback");
        }

        // Unrecognized explicit blocker_class in task_report_outcome must error rather than pollute real_fail_count.
        assert!(
            coord
                .execute(json!({ "action": "task_register", "task_id": "b-guard", "title": "Blocker Guard" }))
                .await
                .unwrap()
                .success
        );
        let cb = coord.execute(json!({ "action": "task_claim", "task_id": "b-guard" })).await.unwrap();
        let epb = serde_json::from_str::<Value>(&cb.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();
        let bad_bc = coord
            .execute(json!({
                "action": "task_report_outcome",
                "task_id": "b-guard",
                "lease_epoch": epb,
                "blocker_class": "completely_invented_taxonomy"
            }))
            .await
            .unwrap();
        assert!(!bad_bc.success);

        // W2b-D7: task_finish_cancel_exit must refuse tasks not in cancelling_awaiting_exit!
        assert!(
            coord
                .execute(json!({ "action": "task_register", "task_id": "w2b-x01", "title": "Never Cancelled" }))
                .await
                .unwrap()
                .success
        );
        let bad_fin = coord
            .execute(json!({ "action": "task_finish_cancel_exit", "task_id": "w2b-x01" }))
            .await
            .unwrap();
        assert!(!bad_fin.success);
        assert_eq!(
            serde_json::from_str::<Value>(&bad_fin.output).unwrap()["task"]["status"],
            "pending"
        );

        // W2-D3: Real session notice delivers to mailbox AND remains visible to read-only coord_poll_notices
        // until acknowledged, while unresolvable recipient remains pending with last_error!
        mem.store("k1", "hello", crate::memory::MemoryCategory::Conversation, Some("chat-live-target"))
            .await
            .unwrap();
        assert!(
            coord
                .execute(json!({
                    "action": "task_register",
                    "tasks": [
                        { "task_id": "n-up", "name": "Notice Up" },
                        { "task_id": "n-real", "name": "Real Target", "depends_on": ["n-up"], "notify_session_key": "chat-live-target" },
                        { "task_id": "n-dead", "name": "Dead Target", "depends_on": ["n-up"], "notify_session_key": "spawn:ghost-target" }
                    ]
                }))
                .await
                .unwrap()
                .success
        );
        let cn = coord.execute(json!({ "action": "task_claim", "task_id": "n-up" })).await.unwrap();
        let epn = serde_json::from_str::<Value>(&cn.output).unwrap()["task"]["lease_epoch"]
            .as_i64()
            .unwrap();
        assert!(
            coord
                .execute(json!({ "action": "task_complete", "task_id": "n-up", "lease_epoch": epn }))
                .await
                .unwrap()
                .success
        );
        let poll_ro = coord.execute(json!({ "action": "coord_poll_notices" })).await.unwrap();
        let poll_val: Value = serde_json::from_str(&poll_ro.output).unwrap();
        assert_eq!(poll_val["count"], 2);
        let statuses: Vec<&str> = poll_val["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["delivery_status"].as_str().unwrap())
            .collect();
        assert!(statuses.contains(&"delivered"), "real session should deliver: {poll_val}");
        assert!(statuses.contains(&"pending"), "dead session should remain pending: {poll_val}");

        let _ = coord
            .execute(json!({ "action": "coord_poll_notices", "acknowledge": true }))
            .await
            .unwrap();
        let poll_all = coord
            .execute(json!({ "action": "coord_poll_notices", "include_all": true }))
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&poll_all.output).unwrap()["count"], 2);

        // DEF-A06-01: Real executables (>64 KiB binaries and scripts) and bare PATH tool names precheck cleanly!
        let pre = coord
            .execute(json!({
                "action": "dep_precheck",
                "dependencies": [
                    { "name": "echo", "probe_path": "/bin/echo", "required_version": "*" },
                    { "name": "git", "required_version": "*" },
                    { "name": "nonexistent-r8-tool-xyz", "required_version": "1.0.0" }
                ]
            }))
            .await
            .unwrap();
        assert!(pre.success);
        let pre_val: Value = serde_json::from_str(&pre.output).unwrap();
        assert_eq!(pre_val["present_count"], 2, "real binaries failed precheck: {pre_val}");
        assert_eq!(pre_val["missing_count"], 1, "missing count mismatch: {pre_val}");
    })
    .await;
}
