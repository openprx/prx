#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use std::fs;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ProjectCoordTool;
use crate::config::project_identity::{ResolveMode, resolve_for_config};
use crate::config::{Config, new_shared};
use crate::memory::SqliteMemory;
use crate::memory::traits::Memory;
use crate::security::{AutonomyLevel, SecurityPolicy};
use crate::tools::Tool;

pub(super) fn setup_auto_coord_env() -> (
    TempDir,
    std::path::PathBuf,
    Config,
    String,
    String,
    Arc<dyn Memory>,
    ProjectCoordTool,
) {
    let umbrella = TempDir::new().unwrap();
    let ws_dir = umbrella.path().join("workspace");
    let repo_dir = umbrella.path().join("repo-auto");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    fs::create_dir_all(&ws_dir).unwrap();
    let mut cfg = Config::default();
    cfg.workspace_dir = ws_dir.clone();
    cfg.config_path = ws_dir.join("config.toml");
    cfg.runtime.workdir = Some(repo_dir);
    cfg.active_project_id = resolve_for_config(&cfg, ResolveMode::Write)
        .unwrap()
        .map(|p| p.project_id);
    let pid = cfg.active_project_id().unwrap();
    let ws_id = cfg.workspace_id().into_owned();
    let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&ws_dir).unwrap());
    let security = Arc::new(SecurityPolicy {
        autonomy: AutonomyLevel::Full,
        workspace_dir: ws_dir.clone(),
        ..SecurityPolicy::default()
    });
    let tool = ProjectCoordTool::new(new_shared(cfg.clone()), Arc::clone(&mem), security);
    (umbrella, ws_dir, cfg, ws_id, pid, mem, tool)
}

#[tokio::test]
async fn auto_01_ten_doc_dependency_groups_recover_identically_with_zero_unmet_executions() {
    let (_umbrella, ws_dir, cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();
    let repo_dir = cfg.effective_working_dir().to_path_buf();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let self_dep = coord
            .execute(json!({ "action": "task_register", "task_id": "bad-self", "depends_on": ["bad-self"] }))
            .await
            .unwrap();
        assert!(!self_dep.success);
        assert!(self_dep.error.unwrap_or_default().contains("self-dependency"));

        let cycle_dep = coord
            .execute(json!({
                "action": "task_register",
                "tasks": [
                    { "task_id": "cyc-a", "name": "Cyc A", "depends_on": ["cyc-b"] },
                    { "task_id": "cyc-b", "name": "Cyc B", "depends_on": ["cyc-a"] }
                ]
            }))
            .await
            .unwrap();
        assert!(!cycle_dep.success);
        assert!(cycle_dep.error.unwrap_or_default().contains("dependency_cycle"));

        let mut specs = Vec::new();
        for g in 0..10 {
            specs.push(json!({
                "task_id": format!("doc-draft-{g}"),
                "name": format!("Draft Doc Group {g}"),
                "assignee_session_key": format!("session:writer-{g}"),
                "acceptance_criteria": "markdown sections complete",
                "depends_on": []
            }));
            specs.push(json!({
                "task_id": format!("doc-review-{g}"),
                "name": format!("Review Doc Group {g}"),
                "assignee_session_key": format!("session:reviewer-{g}"),
                "acceptance_criteria": "links verified",
                "depends_on": [format!("doc-draft-{g}")]
            }));
            specs.push(json!({
                "task_id": format!("doc-publish-{g}"),
                "name": format!("Publish Doc Group {g}"),
                "assignee_session_key": format!("session:publisher-{g}"),
                "acceptance_criteria": "index updated",
                "depends_on": [format!("doc-review-{g}")]
            }));
        }
        specs.push(json!({
            "task_id": "doc-missing-target",
            "name": "Depends on nonexistent target",
            "depends_on": ["ghost-upstream-99"]
        }));

        let reg = coord
            .execute(json!({ "action": "task_register", "tasks": specs }))
            .await
            .unwrap();
        assert!(reg.success, "{:?}", reg.error);
        let reg_val: Value = serde_json::from_str(&reg.output).unwrap();
        assert_eq!(reg_val["blocked_tasks"], json!(["doc-missing-target"]));

        let _ = coord
            .execute(json!({ "action": "task_register", "task_id": "doc-cancelled-up", "title": "Cancelled Up" }))
            .await
            .unwrap();
        let _ = coord
            .execute(json!({ "action": "task_cancel", "task_id": "doc-cancelled-up" }))
            .await
            .unwrap();
        let conflict_reg = coord
            .execute(json!({
                "action": "task_register",
                "task_id": "doc-conflict-child",
                "title": "Depends on cancelled",
                "depends_on": ["doc-cancelled-up"]
            }))
            .await
            .unwrap();
        assert!(conflict_reg.success);
        let conflict_val: Value = serde_json::from_str(&conflict_reg.output).unwrap();
        assert_eq!(conflict_val["registered"][0]["status"], "blocked");
        assert_eq!(conflict_val["registered"][0]["blocker_class"], "state_conflict");

        let mut unmet_executions = 0usize;
        for g in 0..10 {
            for dep_tid in [format!("doc-review-{g}"), format!("doc-publish-{g}")] {
                let res = coord
                    .execute(json!({ "action": "task_claim", "task_id": dep_tid }))
                    .await
                    .unwrap();
                if res.success {
                    unmet_executions += 1;
                } else {
                    assert!(res.error.unwrap_or_default().contains("dependencies_unmet"));
                }
            }
        }
        for blocked_tid in ["doc-missing-target", "doc-conflict-child"] {
            if coord
                .execute(json!({ "action": "task_claim", "task_id": blocked_tid }))
                .await
                .unwrap()
                .success
            {
                unmet_executions += 1;
            }
        }
        assert_eq!(unmet_executions, 0, "unmet dependency executions must be strictly 0");

        for g in 0..5 {
            let tid = format!("doc-draft-{g}");
            let claim = coord
                .execute(json!({ "action": "task_claim", "task_id": tid, "controller_id": "ctrl-1" }))
                .await
                .unwrap();
            assert!(claim.success);
            let epoch = serde_json::from_str::<Value>(&claim.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();
            assert!(
                coord
                    .execute(
                        json!({ "action": "task_complete", "task_id": tid, "lease_epoch": epoch, "summary": "drafted" })
                    )
                    .await
                    .unwrap()
                    .success
            );
        }

        let before_list = coord
            .execute(json!({ "action": "task_list", "limit": 200 }))
            .await
            .unwrap();
        let before_tasks: Value = serde_json::from_str::<Value>(&before_list.output).unwrap()["tasks"].clone();

        let mut cfg_reopened = Config::default();
        cfg_reopened.workspace_dir = ws_dir.clone();
        cfg_reopened.config_path = ws_dir.join("config.toml");
        cfg_reopened.runtime.workdir = Some(repo_dir);
        cfg_reopened.active_project_id = resolve_for_config(&cfg_reopened, ResolveMode::Write)
            .unwrap()
            .map(|p| p.project_id);
        let mem_reopened: Arc<dyn Memory> = Arc::new(SqliteMemory::new(&ws_dir).unwrap());
        let sec_reopened = Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: ws_dir.clone(),
            ..SecurityPolicy::default()
        });
        let coord_reopened = ProjectCoordTool::new(new_shared(cfg_reopened), mem_reopened, sec_reopened);

        assert!(
            coord_reopened
                .execute(json!({ "action": "task_reconcile" }))
                .await
                .unwrap()
                .success
        );
        let after_list = coord_reopened
            .execute(json!({ "action": "task_list", "limit": 200 }))
            .await
            .unwrap();
        let after_tasks: Value = serde_json::from_str::<Value>(&after_list.output).unwrap()["tasks"].clone();
        assert_eq!(before_tasks, after_tasks);

        for g in 5..10 {
            assert!(
                !coord_reopened
                    .execute(json!({ "action": "task_claim", "task_id": format!("doc-review-{g}") }))
                    .await
                    .unwrap()
                    .success
            );
        }
        for g in 0..5 {
            assert!(
                coord_reopened
                    .execute(json!({ "action": "task_claim", "task_id": format!("doc-review-{g}") }))
                    .await
                    .unwrap()
                    .success
            );
        }
    })
    .await;
}

#[tokio::test]
async fn auto_02_twenty_stage_completions_emit_once_each_and_zero_when_unregistered() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let mut standalone = Vec::new();
        for i in 0..5 {
            standalone.push(json!({ "task_id": format!("solo-{i}"), "name": format!("Solo {i}") }));
        }
        assert!(
            coord
                .execute(json!({ "action": "task_register", "tasks": standalone }))
                .await
                .unwrap()
                .success
        );
        for i in 0..5 {
            let tid = format!("solo-{i}");
            let c = coord
                .execute(json!({ "action": "task_claim", "task_id": tid }))
                .await
                .unwrap();
            let ep = serde_json::from_str::<Value>(&c.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();
            assert!(
                coord
                    .execute(json!({ "action": "task_complete", "task_id": tid, "lease_epoch": ep }))
                    .await
                    .unwrap()
                    .success
            );
        }
        let solo_poll = coord.execute(json!({ "action": "coord_poll_notices" })).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&solo_poll.output).unwrap()["count"], 0);

        let mut stages = Vec::new();
        for i in 0..20 {
            stages.push(json!({ "task_id": format!("s1-{i}"), "name": format!("Stage 1 #{i}"), "depends_on": [] }));
            stages.push(json!({
                "task_id": format!("s2-{i}"),
                "name": format!("Stage 2 #{i}"),
                "depends_on": [format!("s1-{i}")],
                "notify_session_key": "console:busy-or-unpinned"
            }));
        }
        assert!(
            coord
                .execute(json!({ "action": "task_register", "tasks": stages }))
                .await
                .unwrap()
                .success
        );

        let mut latencies_ms = Vec::with_capacity(20);
        for i in 0..20 {
            let tid = format!("s1-{i}");
            let c = coord
                .execute(json!({ "action": "task_claim", "task_id": tid }))
                .await
                .unwrap();
            let ep = serde_json::from_str::<Value>(&c.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();
            let t0 = std::time::Instant::now();
            assert!(
                coord
                    .execute(json!({ "action": "task_complete", "task_id": tid, "lease_epoch": ep }))
                    .await
                    .unwrap()
                    .success
            );
            latencies_ms.push(t0.elapsed().as_millis());
        }
        latencies_ms.sort_unstable();
        let p95_ms = latencies_ms[18];
        assert!(p95_ms <= 5_000, "AUTO-02 local p95 must be <= 5000ms, got {p95_ms}ms");

        assert!(
            coord
                .execute(json!({ "action": "task_reconcile" }))
                .await
                .unwrap()
                .success
        );
        let poll_res = coord
            .execute(json!({ "action": "coord_poll_notices", "acknowledge": true }))
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&poll_res.output).unwrap()["count"], 20);
        let after_ack = coord.execute(json!({ "action": "coord_poll_notices" })).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&after_ack.output).unwrap()["count"], 0);
    })
    .await;
}

#[tokio::test]
async fn auto_03_twenty_completions_with_duplicates_and_crash_recovery_deduplicate_cleanly() {
    let (_umbrella, ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        for i in 0..20 {
            let tid = format!("rcpt-task-{i}");
            let rid = format!("run-03-{i}");
            assert!(
                coord
                    .execute(json!({
                        "action": "task_register",
                        "task_id": tid,
                        "title": format!("Receipt Task {i}"),
                        "qa_mode_required": "real_runtime"
                    }))
                    .await
                    .unwrap()
                    .success
            );
            let claim = coord
                .execute(json!({ "action": "task_claim", "task_id": tid, "run_id": rid, "controller_id": "dev:a" }))
                .await
                .unwrap();
            let ep = serde_json::from_str::<Value>(&claim.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();

            let ex1 = coord
                .execute(json!({ "action": "task_execute_record", "task_id": tid, "run_id": rid, "lease_epoch": ep }))
                .await
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(&ex1.output).unwrap()["duplicate"], false);
            let ex_dup = coord
                .execute(json!({ "action": "task_execute_record", "task_id": tid, "run_id": rid, "lease_epoch": ep }))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&ex_dup.output).unwrap()["duplicate"],
                true
            );

            let del1 = coord
                .execute(json!({
                    "action": "task_deliver",
                    "task_id": tid,
                    "run_id": rid,
                    "lease_epoch": ep,
                    "dev_actor": "dev:a",
                    "repo_sha": "1234abcd",
                    "artifact_path": format!("reports/art-{i}.json")
                }))
                .await
                .unwrap();
            let next_ep = serde_json::from_str::<Value>(&del1.output).unwrap()["task"]["lease_epoch"]
                .as_i64()
                .unwrap();
            let del_dup = coord
                .execute(json!({
                    "action": "task_deliver",
                    "task_id": tid,
                    "run_id": rid,
                    "lease_epoch": next_ep,
                    "dev_actor": "dev:a"
                }))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&del_dup.output).unwrap()["duplicate"],
                true
            );

            let stale_ack = coord
                .execute(json!({ "action": "task_ack", "task_id": tid, "run_id": rid, "lease_epoch": 0 }))
                .await
                .unwrap();
            assert!(!stale_ack.success);
            assert!(stale_ack.error.unwrap_or_default().contains("lease_epoch_conflict"));

            assert!(
                coord
                    .execute(json!({ "action": "task_ack", "task_id": tid, "run_id": rid, "lease_epoch": next_ep }))
                    .await
                    .unwrap()
                    .success
            );
            let ack_dup = coord
                .execute(json!({ "action": "task_ack", "task_id": tid, "run_id": rid, "lease_epoch": next_ep }))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&ack_dup.output).unwrap()["duplicate"],
                true
            );

            let qa_args = json!({
                "action": "qa_evaluate",
                "task_id": tid,
                "run_id": rid,
                "qa_actor": "qa:independent",
                "verification_mode": "real_runtime",
                "verdict": "passed",
                "artifact_path": format!("reports/qa-{i}.cast"),
                "evidence_json": { "passed": true, "case": i }
            });
            assert!(coord.execute(qa_args.clone()).await.unwrap().success);
            let qa_dup = coord.execute(qa_args).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&qa_dup.output).unwrap()["duplicate"],
                true
            );

            let rcpts = coord
                .execute(json!({ "action": "task_receipts", "task_id": tid }))
                .await
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(&rcpts.output).unwrap()["count"], 4);
        }

        let _ = coord
            .execute(json!({ "action": "task_claim", "task_id": "crashed-runner-1", "title": "Interrupted Run" }))
            .await
            .unwrap();
        {
            let conn = Connection::open(ws_dir.join("xin").join("tasks.db")).unwrap();
            conn.execute(
                "UPDATE xin_tasks SET lease_expires_at = '2020-01-01T00:00:00Z' WHERE id = 'crashed-runner-1'",
                [],
            )
            .unwrap();
        }
        let rec = coord.execute(json!({ "action": "task_reconcile" })).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&rec.output).unwrap()["pending_verification_tasks"],
            json!(["crashed-runner-1"])
        );
        assert!(
            !coord
                .execute(json!({ "action": "task_claim", "task_id": "crashed-runner-1" }))
                .await
                .unwrap()
                .success
        );

        let verified = coord
            .execute(json!({
                "action": "task_verify_state",
                "task_id": "crashed-runner-1",
                "resolution": "confirm_completed",
                "summary": "Artifact verified intact on disk"
            }))
            .await
            .unwrap();
        assert!(verified.success);
        assert_eq!(
            serde_json::from_str::<Value>(&verified.output).unwrap()["task"]["status"],
            "completed"
        );
    })
    .await;
}

#[tokio::test]
async fn auto_04_thirty_cases_six_blocker_classes_exit75_and_bounded_evidence_retry() {
    let (_umbrella, _ws_dir, _cfg, _ws_id, _pid, _mem, coord) = setup_auto_coord_env();

    crate::tools::effective_autonomy::scope(AutonomyLevel::Full, async {
        let cases: Vec<(Option<i32>, Option<&str>, &str, &str)> = vec![
            (Some(1), None, "cargo test assertion failed at line 42", "real_failure"),
            (Some(2), Some("TEST_FAIL"), "2 unit tests failed", "real_failure"),
            (Some(101), None, "rustc compilation error E0308", "real_failure"),
            (Some(137), None, "process killed during integration assert", "real_failure"),
            (Some(1), Some("ASSERT_ERR"), "mismatch in openapi schema", "real_failure"),
            (None, Some("SLOT_BUSY"), "compile pool 2/2 occupied", "resource_wait"),
            (Some(1), None, "Edge QA SLOT_BUSY waiting for compile slot", "resource_wait"),
            (None, Some("RESOURCE_WAIT"), "waiting on local build slot", "resource_wait"),
            (None, Some("COMPILE_SLOT_FULL"), "queued behind active cargo check", "resource_wait"),
            (Some(1), None, "RESOURCE_WAIT: target lock held", "resource_wait"),
            (None, Some("DEPENDENCY_MISSING"), "psycopg 3.2.10 missing", "dependency_missing"),
            (None, Some("MISSING_DEP"), "CPython 3.12 not installed", "dependency_missing"),
            (None, Some("VERSION_MISMATCH"), "expected 3.2.10 found 3.1.0", "dependency_missing"),
            (Some(1), None, "DEPENDENCY_MISSING: local wheel absent", "dependency_missing"),
            (Some(1), None, "missing_dependency:upstream-schema", "dependency_missing"),
            (Some(75), None, "IAM QA_BUSY skipped pre-run", "not_executed"),
            (Some(75), Some("TEST_FAIL"), "exit 75 overrides generic error tag", "not_executed"),
            (None, Some("EX_TEMPFAIL"), "runner temporary busy", "not_executed"),
            (None, Some("QA_BUSY"), "qa harness occupied; did not run", "not_executed"),
            (Some(1), None, "status=exit status: 75\nexit_code=75\nstdout:", "not_executed"),
            (None, Some("CAPABILITY_UNAVAILABLE"), "process disallowed in isolated cron", "capability_unavailable"),
            (None, Some("TOOL_NOT_PERMITTED"), "tool not in cron allowlist", "capability_unavailable"),
            (None, Some("CONTEXT_CAPABILITY_MISSING"), "chat_schedule handoff needed", "capability_unavailable"),
            (Some(1), None, "CAPABILITY_UNAVAILABLE: missing process tool", "capability_unavailable"),
            (Some(1), None, "TOOL_NOT_PERMITTED in current schedule context", "capability_unavailable"),
            (None, Some("HUMAN_DECISION_REQUIRED"), "ambiguous spec threshold", "human_decision_required"),
            (None, Some("AWAITING_APPROVAL"), "operator signoff needed", "human_decision_required"),
            (None, Some("OPERATOR_DECISION"), "retry budget exhausted", "human_decision_required"),
            (Some(1), None, "HUMAN_DECISION_REQUIRED: schema scope choice", "human_decision_required"),
            (Some(1), None, "AWAITING_HUMAN_DECISION on M0 gate", "human_decision_required"),
        ];
        assert_eq!(cases.len(), 30);

        for (idx, (code, err_code, text, expected_class)) in cases.iter().enumerate() {
            let res = coord
                .execute(json!({ "action": "task_classify_outcome", "exit_code": code, "error_code": err_code, "summary": text }))
                .await
                .unwrap();
            let val: Value = serde_json::from_str(&res.output).unwrap();
            assert_eq!(val["classification"]["blocked"], *expected_class, "case #{idx} ({text})");
        }

        let c75 = coord.execute(json!({ "action": "task_claim", "task_id": "iam-qa-75", "title": "IAM QA" })).await.unwrap();
        let ep75 = serde_json::from_str::<Value>(&c75.output).unwrap()["task"]["lease_epoch"].as_i64().unwrap();
        let rep75 = coord
            .execute(json!({ "action": "task_report_outcome", "task_id": "iam-qa-75", "lease_epoch": ep75, "exit_code": 75, "summary": "QA_BUSY exit75" }))
            .await
            .unwrap();
        let rep75_val: Value = serde_json::from_str(&rep75.output).unwrap();
        assert_ne!(rep75_val["task"]["status"], "completed");
        assert_ne!(rep75_val["task"]["status"], "failed");
        assert_eq!(rep75_val["task"]["blocker_class"], "not_executed");
        assert_eq!(rep75_val["task"]["real_fail_count"], 0);
        assert!(coord.execute(json!({ "action": "task_claim", "task_id": "iam-qa-75" })).await.unwrap().success);

        let cf1 = coord.execute(json!({ "action": "task_claim", "task_id": "bounded-retry-1", "title": "Bounded Retry" })).await.unwrap();
        let ep_f1 = serde_json::from_str::<Value>(&cf1.output).unwrap()["task"]["lease_epoch"].as_i64().unwrap();
        let fail1 = coord
            .execute(json!({
                "action": "task_report_outcome",
                "task_id": "bounded-retry-1",
                "lease_epoch": ep_f1,
                "exit_code": 1,
                "summary": "test failed v1",
                "evidence_fingerprint": "fp-v1"
            }))
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&fail1.output).unwrap()["task"]["real_fail_count"], 1);

        assert!(!coord.execute(json!({ "action": "task_retry", "task_id": "bounded-retry-1" })).await.unwrap().success);
        assert!(!coord.execute(json!({ "action": "task_retry", "task_id": "bounded-retry-1", "evidence_fingerprint": "fp-v1" })).await.unwrap().success);
        assert!(!coord.execute(json!({ "action": "task_claim", "task_id": "bounded-retry-1" })).await.unwrap().success);

        assert!(coord.execute(json!({ "action": "task_retry", "task_id": "bounded-retry-1", "evidence_fingerprint": "fp-v2" })).await.unwrap().success);
        let cf2 = coord.execute(json!({ "action": "task_claim", "task_id": "bounded-retry-1" })).await.unwrap();
        let ep_f2 = serde_json::from_str::<Value>(&cf2.output).unwrap()["task"]["lease_epoch"].as_i64().unwrap();

        let fail2 = coord
            .execute(json!({
                "action": "task_report_outcome",
                "task_id": "bounded-retry-1",
                "lease_epoch": ep_f2,
                "exit_code": 1,
                "summary": "test failed v2",
                "evidence_fingerprint": "fp-v2"
            }))
            .await
            .unwrap();
        let fail2_val: Value = serde_json::from_str(&fail2.output).unwrap();
        assert_eq!(fail2_val["task"]["status"], "blocked");
        assert_eq!(fail2_val["task"]["blocker_class"], "human_decision_required");
        assert!(!coord.execute(json!({ "action": "task_retry", "task_id": "bounded-retry-1", "evidence_fingerprint": "fp-v3" })).await.unwrap().success);
    })
    .await;
}
