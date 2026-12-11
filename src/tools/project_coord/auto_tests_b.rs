#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use std::fs;

use serde_json::{Value, json};

use super::auto_tests_a::setup_auto_coord_env;
use crate::security::AutonomyLevel;
use crate::tools::Tool;

#[tokio::test]
async fn auto_05_two_slots_twenty_tasks_fair_queue_and_unblocked_docs() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        assert!(
            coord
                .execute(json!({
                    "action": "slot_configure",
                    "resource_pool": "compile",
                    "max_slots": 2,
                    "wait_warn_secs": 300
                }))
                .await
                .unwrap()
                .success
        );

        let mut specs = Vec::new();
        for i in 0..20 {
            specs.push(json!({
                "task_id": format!("compile-{i:02}"),
                "name": format!("Compile Job {i:02}"),
                "resource_pool": "compile",
                "priority": 1
            }));
        }
        for d in 0..5 {
            specs.push(json!({
                "task_id": format!("doc-free-{d}"),
                "name": format!("Independent Doc {d}"),
                "priority": 1
            }));
        }
        assert!(
            coord
                .execute(json!({ "action": "task_register", "tasks": specs }))
                .await
                .unwrap()
                .success
        );

        let mut active_compile: Vec<(String, i64)> = Vec::new();
        let mut peak_concurrency = 0usize;

        for first_tid in ["compile-00", "compile-01"] {
            let c = coord
                .execute(
                    json!({ "action": "task_claim", "task_id": first_tid, "controller_id": format!("w-{first_tid}") }),
                )
                .await
                .unwrap();
            assert!(c.success);
            let ep = serde_json::from_str::<Value>(&c.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();
            active_compile.push((first_tid.to_string(), ep));
            peak_concurrency = peak_concurrency.max(active_compile.len());
        }

        for q in 2..6 {
            let busy = coord
                .execute(
                    json!({ "action": "task_claim", "task_id": format!("compile-{q:02}"), "controller_id": "w-extra" }),
                )
                .await
                .unwrap();
            assert!(!busy.success);
            let busy_val: Value = serde_json::from_str(&busy.output).unwrap();
            assert_eq!(busy_val["reason"], "slot_busy");
            assert_eq!(busy_val["active_slots"], 2);
            assert_eq!(busy_val["max_slots"], 2);
        }

        let mut completed_docs = 0usize;
        for _ in 0..5 {
            let next_doc = coord
                .execute(json!({ "action": "task_claim_next", "controller_id": "w-docs" }))
                .await
                .unwrap();
            assert!(next_doc.success);
            let doc_val: Value = serde_json::from_str(&next_doc.output).unwrap();
            assert_eq!(doc_val["claimed"], true);
            let tid = doc_val["task"]["task_id"].as_str().unwrap().to_string();
            assert!(tid.starts_with("doc-free-"));
            let ep = doc_val["task"]["lease_epoch"].as_i64().unwrap();
            assert!(
                coord
                    .execute(json!({ "action": "task_complete", "task_id": tid, "lease_epoch": ep }))
                    .await
                    .unwrap()
                    .success
            );
            completed_docs += 1;
        }
        assert_eq!(completed_docs, 5);

        let mut completed_compile = Vec::new();
        while !active_compile.is_empty() {
            let (fin_tid, fin_ep) = active_compile.remove(0);
            assert!(
                coord
                    .execute(json!({ "action": "task_complete", "task_id": fin_tid, "lease_epoch": fin_ep }))
                    .await
                    .unwrap()
                    .success
            );
            completed_compile.push(fin_tid);

            let st = coord
                .execute(json!({ "action": "slot_status", "resource_pool": "compile" }))
                .await
                .unwrap();
            let st_val: Value = serde_json::from_str(&st.output).unwrap();
            assert!(st_val["pools"][0]["active_slots"].as_u64().unwrap() <= 2);

            if completed_compile.len() + active_compile.len() < 20 {
                let mut passes = 0usize;
                let mut advanced = false;
                while passes < 2 {
                    passes += 1;
                    let next_c = coord
                        .execute(json!({
                            "action": "task_claim_next",
                            "resource_pool": "compile",
                            "controller_id": format!("w-pass-{}", completed_compile.len())
                        }))
                        .await
                        .unwrap();
                    if next_c.success {
                        let v: Value = serde_json::from_str(&next_c.output).unwrap();
                        if v["claimed"] == true {
                            let c_tid = v["task"]["task_id"].as_str().unwrap().to_string();
                            let c_ep = v["task"]["lease_epoch"].as_i64().unwrap();
                            active_compile.push((c_tid, c_ep));
                            peak_concurrency = peak_concurrency.max(active_compile.len());
                            advanced = true;
                            break;
                        }
                    }
                }
                assert!(advanced && passes <= 2);
            }
        }

        assert!(peak_concurrency <= 2);
        assert_eq!(completed_compile.len(), 20);
        assert_eq!(
            &completed_compile[..4],
            &["compile-00", "compile-01", "compile-02", "compile-03"]
        );
    })
    .await;
}

#[tokio::test]
async fn auto_06_ten_dependency_checks_and_failed_prep_zero_external_mutation() {
    let (umbrella, ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    let external_dir = umbrella.path().join("external-system-packages");
    fs::create_dir_all(&external_dir).unwrap();
    fs::write(external_dir.join("system-python.marker"), "untouched-v1").unwrap();

    let cache_root = ws_dir.join("approved-dep-cache");
    fs::create_dir_all(&cache_root).unwrap();
    for i in 0..5 {
        let d = cache_root.join(format!("dep-ok-{i}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("VERSION"), format!("1.{i}.0\n")).unwrap();
        fs::write(d.join("lib.txt"), format!("payload-{i}")).unwrap();
    }

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let mut manifest = Vec::new();
        for i in 0..5 {
            manifest.push(json!({
                "name": format!("dep-ok-{i}"),
                "required_version": format!("1.{i}.0"),
                "probe_path": format!("approved-dep-cache/dep-ok-{i}/VERSION"),
                "approved_local_source_dir": format!("approved-dep-cache/dep-ok-{i}")
            }));
        }
        for m in 0..5 {
            manifest.push(json!({
                "name": format!("dep-missing-{m}"),
                "required_version": "3.2.10",
                "probe_path": format!("approved-dep-cache/dep-missing-{m}/VERSION")
            }));
        }

        let pre = coord.execute(json!({ "action": "dep_precheck", "dependencies": manifest })).await.unwrap();
        assert!(pre.success);
        let pre_val: Value = serde_json::from_str(&pre.output).unwrap();
        assert_eq!(pre_val["total"], 10);
        assert_eq!(pre_val["present_count"], 5);
        assert_eq!(pre_val["missing_count"], 5);

        let bad_url = coord
            .execute(json!({
                "action": "dep_precheck",
                "dependencies": [{
                    "name": "untrusted-pkg",
                    "required_version": "1.0.0",
                    "approved_local_source_dir": "https://example.invalid/pkg.tar.gz"
                }]
            }))
            .await
            .unwrap();
        let bad_val: Value = serde_json::from_str(&bad_url.output).unwrap();
        assert_eq!(bad_val["unapproved_count"], 1);

        let fail_prep = coord
            .execute(json!({
                "action": "dep_prepare_isolated",
                "dependencies": [
                    { "name": "dep-ok-0", "required_version": "1.0.0", "approved_local_source_dir": "approved-dep-cache/dep-ok-0" },
                    { "name": "dep-missing-fail", "required_version": "3.2.10", "approved_local_source_dir": "approved-dep-cache/dep-missing-fail" }
                ]
            }))
            .await
            .unwrap();
        assert!(!fail_prep.success);
        assert_eq!(serde_json::from_str::<Value>(&fail_prep.output).unwrap()["scratch_cleaned"], true);

        let fail_verify_cmd = coord
            .execute(json!({
                "action": "dep_prepare_isolated",
                "dependencies": [{ "name": "dep-ok-0", "required_version": "1.0.0", "approved_local_source_dir": "approved-dep-cache/dep-ok-0" }],
                "verify_command": "exit 1"
            }))
            .await
            .unwrap();
        assert!(!fail_verify_cmd.success);
        assert_eq!(serde_json::from_str::<Value>(&fail_verify_cmd.output).unwrap()["scratch_cleaned"], true);

        let tmp_root = ws_dir.join("tmp");
        let leftover_count = if tmp_root.exists() { fs::read_dir(&tmp_root).unwrap().count() } else { 0 };
        assert_eq!(leftover_count, 0);
        assert_eq!(fs::read_to_string(external_dir.join("system-python.marker")).unwrap(), "untouched-v1");
        assert_eq!(fs::read_dir(&external_dir).unwrap().count(), 1);
    })
    .await;
}

#[tokio::test]
async fn auto_08_ten_qa_gate_cases_zero_false_exits() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        struct QaCase {
            id: &'static str,
            qa_actor: &'static str,
            mode: &'static str,
            verdict: &'static str,
            artifact: Option<&'static str>,
            evidence: Option<Value>,
            should_exit: bool,
        }

        let cases = [
            QaCase { id: "qa-pass-1", qa_actor: "qa:v-a", mode: "real_runtime", verdict: "passed", artifact: Some("reports/pg-1.cast"), evidence: Some(json!({"passed": 52})), should_exit: true },
            QaCase { id: "qa-pass-2", qa_actor: "qa:v-b", mode: "real_runtime", verdict: "passed", artifact: Some("reports/pg-2.cast"), evidence: Some(json!({"passed": 18})), should_exit: true },
            QaCase { id: "qa-fail-1", qa_actor: "qa:v-a", mode: "real_runtime", verdict: "failed", artifact: Some("reports/fail-1.log"), evidence: Some(json!({"failed": 2})), should_exit: false },
            QaCase { id: "qa-fail-2", qa_actor: "qa:v-b", mode: "real_runtime", verdict: "failed", artifact: Some("reports/fail-2.log"), evidence: Some(json!({"failed": 1})), should_exit: false },
            QaCase { id: "qa-notexec-1", qa_actor: "qa:v-a", mode: "real_runtime", verdict: "not_executed", artifact: Some("reports/b-1.log"), evidence: Some(json!({"exit_code": 75})), should_exit: false },
            QaCase { id: "qa-notexec-2", qa_actor: "qa:v-b", mode: "real_runtime", verdict: "not_executed", artifact: Some("reports/b-2.log"), evidence: Some(json!({"reason": "QA_BUSY"})), should_exit: false },
            QaCase { id: "qa-mock-1", qa_actor: "qa:v-a", mode: "mock_only", verdict: "passed", artifact: Some("reports/m-1.json"), evidence: Some(json!({"mock": "8/8"})), should_exit: false },
            QaCase { id: "qa-mock-2", qa_actor: "qa:v-b", mode: "substitute", verdict: "mock_only", artifact: Some("reports/m-2.json"), evidence: Some(json!({"double": "7/7"})), should_exit: false },
            QaCase { id: "qa-noev-1", qa_actor: "qa:v-a", mode: "real_runtime", verdict: "passed", artifact: None, evidence: Some(json!({"note": "no art"})), should_exit: false },
            QaCase { id: "qa-noev-2", qa_actor: "qa:v-b", mode: "real_runtime", verdict: "passed", artifact: Some("reports/c.log"), evidence: None, should_exit: false },
            QaCase { id: "qa-selfcert", qa_actor: "dev:author-1", mode: "real_runtime", verdict: "passed", artifact: Some("reports/self.cast"), evidence: Some(json!({"self": true})), should_exit: false },
        ];

        let mut false_exits = 0usize;
        let mut valid_exits = 0usize;

        for c in &cases {
            assert!(coord.execute(json!({ "action": "task_register", "task_id": c.id, "title": c.id, "qa_mode_required": "real_runtime" })).await.unwrap().success);
            let claim = coord.execute(json!({ "action": "task_claim", "task_id": c.id, "controller_id": "dev:author-1" })).await.unwrap();
            let ep = serde_json::from_str::<Value>(&claim.output).unwrap()["task"]["lease_epoch"].as_i64().unwrap();
            assert!(coord.execute(json!({ "action": "task_deliver", "task_id": c.id, "lease_epoch": ep, "dev_actor": "dev:author-1", "repo_sha": "deadbeef" })).await.unwrap().success);

            let eval = coord
                .execute(json!({
                    "action": "qa_evaluate",
                    "task_id": c.id,
                    "qa_actor": c.qa_actor,
                    "verification_mode": c.mode,
                    "verdict": c.verdict,
                    "artifact_path": c.artifact,
                    "evidence_json": c.evidence
                }))
                .await
                .unwrap();
            let eval_val: Value = serde_json::from_str(&eval.output).unwrap();
            let exited = eval.success && eval_val["task"]["status"] == "completed";
            if c.should_exit {
                assert!(exited, "valid QA case '{}' should have exited: {:?}", c.id, eval.error);
                valid_exits += 1;
            } else if exited {
                false_exits += 1;
            }
        }

        assert_eq!(valid_exits, 2);
        assert_eq!(false_exits, 0);
    })
    .await;
}

#[tokio::test]
async fn auto_09_thirty_pause_cancel_and_human_decision_controls() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let bind = coord
            .execute(json!({ "action": "schedule_source_bind", "schedule_source": "chat_schedule", "notify_session_key": "console:main" }))
            .await
            .unwrap();
        assert!(bind.success);
        assert_eq!(serde_json::from_str::<Value>(&bind.output).unwrap()["active_schedule_source"], "chat_schedule");

        let mut dispatches_after_control = 0usize;

        for i in 0..10 {
            let tid = format!("pause-probe-{i}");
            assert!(coord.execute(json!({ "action": "task_register", "task_id": tid, "title": tid })).await.unwrap().success);
            assert!(coord.execute(json!({ "action": "project_pause", "summary": format!("freeze #{i}") })).await.unwrap().success);

            if coord.execute(json!({ "action": "task_claim", "task_id": tid })).await.unwrap().success {
                dispatches_after_control += 1;
            }
            let next_while_paused = coord.execute(json!({ "action": "task_claim_next" })).await.unwrap();
            if next_while_paused.success && serde_json::from_str::<Value>(&next_while_paused.output).unwrap()["claimed"] == true {
                dispatches_after_control += 1;
            }

            assert!(!coord.execute(json!({ "action": "project_resume", "explicit_allow": false })).await.unwrap().success);
            assert!(coord.execute(json!({ "action": "project_resume", "explicit_allow": true })).await.unwrap().success);
        }

        for i in 0..10 {
            let tid = format!("cancel-probe-{i}");
            let dep_tid = format!("cancel-child-{i}");
            let cancellable = i < 5;
            assert!(
                coord
                    .execute(json!({
                        "action": "task_register",
                        "tasks": [
                            { "task_id": tid, "name": tid, "cancellable": cancellable },
                            { "task_id": dep_tid, "name": dep_tid, "depends_on": [tid] }
                        ]
                    }))
                    .await
                    .unwrap()
                    .success
            );
            if !cancellable {
                assert!(coord.execute(json!({ "action": "task_claim", "task_id": tid, "cancellable": false })).await.unwrap().success);
            }
            let can = coord.execute(json!({ "action": "task_cancel", "task_id": tid, "summary": "operator stop" })).await.unwrap();
            assert!(can.success);
            let can_val: Value = serde_json::from_str(&can.output).unwrap();
            if cancellable {
                assert_eq!(can_val["cancelled"], true);
            } else {
                assert_eq!(can_val["awaiting_exit"], true);
                assert_eq!(can_val["task"]["status"], "cancelling_awaiting_exit");
            }

            if coord.execute(json!({ "action": "task_claim", "task_id": tid })).await.unwrap().success {
                dispatches_after_control += 1;
            }
            if coord.execute(json!({ "action": "task_claim", "task_id": dep_tid })).await.unwrap().success {
                dispatches_after_control += 1;
            }
            if !cancellable {
                let fin = coord.execute(json!({ "action": "task_finish_cancel_exit", "task_id": tid })).await.unwrap();
                assert!(fin.success);
                assert_eq!(serde_json::from_str::<Value>(&fin.output).unwrap()["task"]["status"], "cancelled");
            }
        }

        for i in 0..10 {
            let tid = format!("human-gate-{i}");
            assert!(coord.execute(json!({ "action": "task_register", "task_id": tid, "title": tid })).await.unwrap().success);
            assert!(coord.execute(json!({ "action": "human_decision_gate", "task_id": tid, "summary": "signoff" })).await.unwrap().success);

            if coord.execute(json!({ "action": "task_claim", "task_id": tid })).await.unwrap().success {
                dispatches_after_control += 1;
            }
            if coord.execute(json!({ "action": "task_retry", "task_id": tid, "evidence_fingerprint": "fp-bypass" })).await.unwrap().success {
                dispatches_after_control += 1;
            }
            assert!(
                !coord
                    .execute(json!({ "action": "human_decision_resolve", "task_id": tid, "decision": "approve", "explicit_allow": false }))
                    .await
                    .unwrap()
                    .success
            );

            let decision = if i % 2 == 0 { "approve" } else { "reject" };
            assert!(
                coord
                    .execute(json!({ "action": "human_decision_resolve", "task_id": tid, "decision": decision, "explicit_allow": true }))
                    .await
                    .unwrap()
                    .success
            );
            let claim_after = coord.execute(json!({ "action": "task_claim", "task_id": tid })).await.unwrap();
            if decision == "approve" {
                assert!(claim_after.success);
            } else {
                assert!(!claim_after.success);
            }
        }

        assert_eq!(dispatches_after_control, 0);
    })
    .await;
}
