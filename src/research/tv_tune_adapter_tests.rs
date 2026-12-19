use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::tempdir;

use super::tv_tune_adapter::{
    TV_TUNE_ADAPTER_SCHEMA_V1, TV_TUNE_BASELINE_CONTEXT_TOKENS, TV_TUNE_EVENT_SCHEMA_V1, TvCandidateProposal,
    TvTuneAdapter, TvTuneCommandSpec, TvTuneCompareRequest, TvTuneError, TvTuneEventV1, TvTuneExecOutput,
    TvTuneExecutor, TvTuneExportRequest, TvTuneGovernancePolicy, TvTuneInspectRequest, TvTuneOperation,
    TvTuneSessionCheckpoint, TvTuneStatusRequest, TvTuneSubmitRequest, load_tune_event_ledger,
    tv_tune_operation_manifest,
};

#[derive(Clone, Default)]
struct RecordingExecutor {
    calls: Arc<Mutex<Vec<TvTuneCommandSpec>>>,
    responses: Arc<Mutex<BTreeMap<String, TvTuneExecOutput>>>,
}

impl RecordingExecutor {
    fn with_response(self, op: TvTuneOperation, out: TvTuneExecOutput) -> Self {
        self.responses.lock().insert(op.as_str().to_owned(), out);
        self
    }

    fn calls(&self) -> Vec<TvTuneCommandSpec> {
        self.calls.lock().clone()
    }
}

#[async_trait]
impl TvTuneExecutor for RecordingExecutor {
    async fn run_command(&self, spec: &TvTuneCommandSpec) -> Result<TvTuneExecOutput, TvTuneError> {
        self.calls.lock().push(spec.clone());
        let resp = self.responses.lock().get(spec.operation.as_str()).cloned();
        resp.map_or_else(
            || {
                Err(TvTuneError::ExecutorFailed {
                    operation: spec.operation.as_str().to_owned(),
                    detail: "no stub response registered".to_owned(),
                })
            },
            Ok,
        )
    }
}

fn ok_json_output(value: &Value) -> TvTuneExecOutput {
    TvTuneExecOutput {
        exit_code: 0,
        stdout: serde_json::to_string(value).expect("test: serialize stub output"),
        stderr: String::new(),
    }
}

#[test]
fn u23_cross_repo_wire_parity_with_tensvode_prx_contract() {
    // Exact 4-field JSON produced by Tensvode `PrxCandidateProposal`.
    let tv_prop_json = r#"{
        "candidate_id": "io8",
        "candidate_digest": "sha256_deadbeef",
        "attempts_to_modify_acceptance_rules": false,
        "requests_auto_release": false
    }"#;
    let parsed_prop: TvCandidateProposal =
        serde_json::from_str(tv_prop_json).expect("test: deserialize TV PrxCandidateProposal");
    assert_eq!(parsed_prop.candidate_id, "io8");
    assert_eq!(parsed_prop.candidate_digest, "sha256_deadbeef");
    assert!(!parsed_prop.auto_activate);
    assert_eq!(parsed_prop.context_tokens, None);

    // Exact `tv.tune.event.v1` JSON from `docs/prx_tune_contract.md`.
    let tv_event_json = r#"{
        "schema": "tv.tune.event.v1",
        "event_seq": 1,
        "experiment_id": "exp_01",
        "operation": "tune.propose",
        "candidate_id": "io8",
        "candidate_digest": "sha256_hex",
        "checkpoint_persisted": true,
        "status": "accepted",
        "detail": "bounded proposal checkpointed"
    }"#;
    let parsed_ev: TvTuneEventV1 = serde_json::from_str(tv_event_json).expect("test: deserialize TV PrxTuneEventV1");
    assert_eq!(parsed_ev.schema, TV_TUNE_EVENT_SCHEMA_V1);
    assert_eq!(parsed_ev.operation, TvTuneOperation::Propose);

    // Exact 6-field checkpoint JSON matching TV `PrxTuneSessionContract`.
    let ckpt = TvTuneSessionCheckpoint::new("exp_01", 4).expect("test: new checkpoint");
    let raw = ckpt.to_checkpoint_json().expect("test: serialize checkpoint");
    let obj: Value = serde_json::from_str(&raw).expect("test: parse checkpoint value");
    let keys: Vec<&str> = obj
        .as_object()
        .expect("test: checkpoint object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "cancelled",
            "checkpoint_count",
            "events",
            "experiment_id",
            "max_proposals",
            "seen_candidate_digests"
        ]
    );
    let restored = TvTuneSessionCheckpoint::from_checkpoint_json(&raw).expect("test: round-trip checkpoint");
    assert_eq!(restored, ckpt);

    let manifest = tv_tune_operation_manifest();
    assert_eq!(
        manifest.get("schema").and_then(Value::as_str),
        Some(TV_TUNE_ADAPTER_SCHEMA_V1)
    );
    assert_eq!(
        manifest.get("event_schema").and_then(Value::as_str),
        Some(TV_TUNE_EVENT_SCHEMA_V1)
    );
    assert_eq!(
        manifest.get("baseline_context_tokens").and_then(Value::as_u64),
        Some(TV_TUNE_BASELINE_CONTEXT_TOKENS)
    );
    assert_eq!(
        manifest
            .get("governance")
            .and_then(|g| g.get("auto_activate"))
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        manifest.get("operations").and_then(Value::as_array).expect("ops").len(),
        7
    );
}

#[tokio::test]
async fn u23_all_seven_bounded_operations_and_disconnect_durability() {
    let dir = tempdir().expect("test: tempdir");
    let executor = RecordingExecutor::default()
        .with_response(
            TvTuneOperation::Inspect,
            ok_json_output(&json!({
                "experiment_id": "exp_prx_u23",
                "active_lease": "gpu-group-0",
                "context_length": TV_TUNE_BASELINE_CONTEXT_TOKENS,
                "raw_evidence_paths": ["runs/exp_prx_u23/evidence.jsonl"]
            })),
        )
        .with_response(
            TvTuneOperation::Submit,
            ok_json_output(&json!({
                "trial_id": "trial_001",
                "queued": true,
                "auto_activate": false,
                "baseline_context_tokens": TV_TUNE_BASELINE_CONTEXT_TOKENS
            })),
        )
        .with_response(
            TvTuneOperation::Status,
            ok_json_output(&json!({
                "queue_state": "running",
                "budget_used_secs": 12,
                "baseline_context_tokens": TV_TUNE_BASELINE_CONTEXT_TOKENS
            })),
        )
        .with_response(
            TvTuneOperation::Compare,
            ok_json_output(&json!({
                "paired_log_speedup_mean": 0.142,
                "bootstrap_ci_95": [0.081, 0.203],
                "cluster_count": 8
            })),
        )
        .with_response(
            TvTuneOperation::Export,
            ok_json_output(&json!({
                "archive_path": "exports/exp_prx_u23_redacted.tar.zst",
                "redacted": true,
                "checksums_sha256": { "summary.json": "abcd" }
            })),
        );

    let mut adapter = TvTuneAdapter::create(
        dir.path(),
        "exp_prx_u23",
        3,
        TvTuneGovernancePolicy::strict(),
        executor.clone(),
    )
    .expect("test: create adapter");

    // 1. tune.inspect (read-only)
    let inspect = adapter
        .inspect(&TvTuneInspectRequest {
            run_dir: "runs/exp_prx_u23".to_owned(),
        })
        .await
        .expect("test: inspect");
    assert_eq!(inspect.operation, TvTuneOperation::Inspect);
    assert_eq!(inspect.baseline_context_tokens, TV_TUNE_BASELINE_CONTEXT_TOKENS);
    assert!(!inspect.auto_activate);
    assert_eq!(adapter.checkpoint().checkpoint_count, 0);

    // 2. tune.propose (bounded write)
    let propose_ev = adapter
        .propose(&TvCandidateProposal {
            candidate_id: "io8".to_owned(),
            candidate_digest: "dig_io8_001".to_owned(),
            attempts_to_modify_acceptance_rules: false,
            requests_auto_release: false,
            auto_activate: false,
            context_tokens: Some(TV_TUNE_BASELINE_CONTEXT_TOKENS),
        })
        .expect("test: propose");
    assert_eq!(propose_ev.schema, TV_TUNE_EVENT_SCHEMA_V1);
    assert_eq!(propose_ev.event_seq, 1);
    assert_eq!(propose_ev.operation, TvTuneOperation::Propose);
    assert!(propose_ev.checkpoint_persisted);

    // 3. tune.submit (bounded write)
    let submit_res = adapter
        .submit(&TvTuneSubmitRequest {
            candidate_id: "io8".to_owned(),
            candidate_digest: "dig_io8_001".to_owned(),
            plan_path: "plans/io8_plan.json".to_owned(),
            device_group_lease: "gpu-group-0".to_owned(),
            max_wall_secs: 600,
            max_trials: 4,
            mode: "resident".to_owned(),
            offline: true,
            auto_activate: false,
            attempts_to_modify_acceptance_rules: false,
            requests_auto_release: false,
            context_tokens: TV_TUNE_BASELINE_CONTEXT_TOKENS,
        })
        .await
        .expect("test: submit");
    assert_eq!(submit_res.event.event_seq, 2);
    assert_eq!(submit_res.event.operation, TvTuneOperation::Submit);
    assert!(!submit_res.auto_activate);
    assert_eq!(submit_res.context_tokens, TV_TUNE_BASELINE_CONTEXT_TOKENS);

    // 4. tune.status (read-only)
    let status = adapter
        .status(&TvTuneStatusRequest {
            run_dir: "runs/exp_prx_u23".to_owned(),
        })
        .await
        .expect("test: status");
    assert_eq!(status.checkpoint_count, 2);
    assert_eq!(status.latest_event_seq, 2);
    assert_eq!(status.proposals_used, 1);
    assert!(!status.auto_activate);

    // 5. tune.compare (read-only)
    let cmp = adapter
        .compare(&TvTuneCompareRequest {
            run_dir: "runs/exp_prx_u23".to_owned(),
        })
        .await
        .expect("test: compare");
    assert_eq!(cmp.operation, TvTuneOperation::Compare);
    assert_eq!(cmp.tv_payload.get("cluster_count").and_then(Value::as_u64), Some(8));
    assert_eq!(adapter.checkpoint().checkpoint_count, 2);

    // 6. tune.export (read-only, mandatory --redact)
    let export = adapter
        .export(&TvTuneExportRequest {
            run_dir: "runs/exp_prx_u23".to_owned(),
            out_dir: "exports/exp_prx_u23".to_owned(),
            redact: true,
        })
        .await
        .expect("test: export");
    assert!(export.redacted);
    assert_eq!(export.payload_sha256.len(), 64);
    assert_eq!(adapter.checkpoint().checkpoint_count, 2);

    // 7. tune.cancel (control, durable checkpoint)
    let cancel_ev = adapter
        .cancel("operator requested graceful stop")
        .expect("test: cancel");
    assert_eq!(cancel_ev.event_seq, 3);
    assert_eq!(cancel_ev.operation, TvTuneOperation::Cancel);
    assert!(cancel_ev.checkpoint_persisted);
    assert!(adapter.checkpoint().cancelled);

    // Verify exact Tensvode CLI argv contracts for all 5 CLI-backed operations.
    let calls = executor.calls();
    assert_eq!(calls.len(), 5);
    let actual_argvs: Vec<Vec<&str>> = calls
        .iter()
        .map(|c| c.argv.iter().map(String::as_str).collect())
        .collect();
    assert_eq!(
        actual_argvs,
        vec![
            vec!["bench", "tune", "status", "--run", "runs/exp_prx_u23", "--json"],
            vec![
                "bench",
                "tune",
                "run",
                "--plan",
                "plans/io8_plan.json",
                "--mode",
                "resident",
                "--offline"
            ],
            vec!["bench", "tune", "status", "--run", "runs/exp_prx_u23", "--json"],
            vec!["bench", "tune", "compare", "--run", "runs/exp_prx_u23"],
            vec![
                "bench",
                "tune",
                "export",
                "--run",
                "runs/exp_prx_u23",
                "--redact",
                "--out",
                "exports/exp_prx_u23"
            ],
        ]
    );

    // Simulate disconnect and independent reload from disk with zero checkpoint loss.
    let ledger_path = adapter.ledger_path();
    drop(adapter);

    let reloaded = TvTuneAdapter::open_existing(dir.path(), TvTuneGovernancePolicy::strict(), executor)
        .expect("test: reload durable session after disconnect");
    assert_eq!(reloaded.checkpoint().checkpoint_count, 3);
    assert_eq!(reloaded.checkpoint().events.len(), 3);
    assert!(reloaded.checkpoint().seen_candidate_digests.contains("dig_io8_001"));
    assert!(reloaded.checkpoint().cancelled);

    let ledger_events = load_tune_event_ledger(&ledger_path).expect("test: load event ledger");
    assert_eq!(ledger_events, reloaded.checkpoint().events);
}

#[tokio::test]
async fn u23_negative_controls_forbid_rule_mutation_auto_activate_and_low_context_atomically() {
    // Weakened governance policies MUST fail closed.
    assert_eq!(
        TvTuneGovernancePolicy {
            auto_activate: true,
            ..TvTuneGovernancePolicy::strict()
        }
        .validate(),
        Err(TvTuneError::AutoReleaseForbidden)
    );
    assert_eq!(
        TvTuneGovernancePolicy {
            allow_acceptance_rule_mutation: true,
            ..TvTuneGovernancePolicy::strict()
        }
        .validate(),
        Err(TvTuneError::AcceptanceRuleMutationForbidden)
    );
    assert_eq!(
        TvTuneGovernancePolicy {
            allow_auto_release: true,
            ..TvTuneGovernancePolicy::strict()
        }
        .validate(),
        Err(TvTuneError::AutoReleaseForbidden)
    );
    assert!(matches!(
        TvTuneGovernancePolicy {
            min_context_tokens: 32_768,
            ..TvTuneGovernancePolicy::strict()
        }
        .validate(),
        Err(TvTuneError::ContextBaselineViolation {
            observed: 32_768,
            required: TV_TUNE_BASELINE_CONTEXT_TOKENS
        })
    ));

    let dir = tempdir().expect("test: tempdir");
    let executor = RecordingExecutor::default().with_response(
        TvTuneOperation::Submit,
        ok_json_output(&json!({ "auto_activate": true })),
    );
    let mut adapter = TvTuneAdapter::create(
        dir.path(),
        "exp_neg_01",
        1,
        TvTuneGovernancePolicy::strict(),
        executor.clone(),
    )
    .expect("test: create");

    let valid_prop = TvCandidateProposal {
        candidate_id: "c1".to_owned(),
        candidate_digest: "dig_1".to_owned(),
        attempts_to_modify_acceptance_rules: false,
        requests_auto_release: false,
        auto_activate: false,
        context_tokens: Some(TV_TUNE_BASELINE_CONTEXT_TOKENS),
    };
    adapter.propose(&valid_prop).expect("test: accept first proposal");
    let snap_before = adapter.checkpoint().clone();
    let disk_before = fs::read_to_string(adapter.checkpoint_path()).expect("test: read disk ckpt");

    // 1. Duplicate digest rejected atomically.
    assert!(matches!(
        adapter.propose(&valid_prop),
        Err(TvTuneError::DuplicateCandidate { .. })
    ));

    // 2. Acceptance rule mutation rejected atomically.
    let mut bad_rules = valid_prop.clone();
    bad_rules.candidate_digest = "dig_2".to_owned();
    bad_rules.attempts_to_modify_acceptance_rules = true;
    assert_eq!(
        adapter.propose(&bad_rules),
        Err(TvTuneError::AcceptanceRuleMutationForbidden)
    );

    // 3. Auto-release / auto_activate rejected atomically.
    let mut bad_release = valid_prop.clone();
    bad_release.candidate_digest = "dig_3".to_owned();
    bad_release.requests_auto_release = true;
    assert_eq!(adapter.propose(&bad_release), Err(TvTuneError::AutoReleaseForbidden));

    let mut bad_activate = valid_prop.clone();
    bad_activate.candidate_digest = "dig_4".to_owned();
    bad_activate.auto_activate = true;
    assert_eq!(adapter.propose(&bad_activate), Err(TvTuneError::AutoReleaseForbidden));

    // 4. Below-1M context baseline rejected atomically.
    let mut bad_ctx = valid_prop.clone();
    bad_ctx.candidate_digest = "dig_5".to_owned();
    bad_ctx.context_tokens = Some(500_000);
    assert!(matches!(
        adapter.propose(&bad_ctx),
        Err(TvTuneError::ContextBaselineViolation { observed: 500_000, .. })
    ));

    // 5. Exceeding max_proposals (= 1) rejected atomically without leaking digest.
    let mut over_cap = valid_prop;
    over_cap.candidate_digest = "dig_over_cap".to_owned();
    assert_eq!(
        adapter.propose(&over_cap),
        Err(TvTuneError::ProposalLimitReached { max_proposals: 1 })
    );

    // State in memory AND on disk MUST remain bit-identical after all rejected proposals.
    assert_eq!(adapter.checkpoint(), &snap_before);
    assert_eq!(
        fs::read_to_string(adapter.checkpoint_path()).expect("test: read disk ckpt"),
        disk_before
    );

    // 6. Submit negative controls: pre-execution rejections must never invoke executor.
    let base_submit = TvTuneSubmitRequest {
        candidate_id: "c1".to_owned(),
        candidate_digest: "dig_1".to_owned(),
        plan_path: "plans/c1.json".to_owned(),
        device_group_lease: "lease-0".to_owned(),
        max_wall_secs: 120,
        max_trials: 2,
        mode: "resident".to_owned(),
        offline: true,
        auto_activate: false,
        attempts_to_modify_acceptance_rules: false,
        requests_auto_release: false,
        context_tokens: TV_TUNE_BASELINE_CONTEXT_TOKENS,
    };

    let mut s_auto = base_submit.clone();
    s_auto.auto_activate = true;
    assert_eq!(adapter.submit(&s_auto).await, Err(TvTuneError::AutoReleaseForbidden));

    let mut s_rules = base_submit.clone();
    s_rules.attempts_to_modify_acceptance_rules = true;
    assert_eq!(
        adapter.submit(&s_rules).await,
        Err(TvTuneError::AcceptanceRuleMutationForbidden)
    );

    let mut s_ctx = base_submit.clone();
    s_ctx.context_tokens = 32_768;
    assert!(matches!(
        adapter.submit(&s_ctx).await,
        Err(TvTuneError::ContextBaselineViolation { observed: 32_768, .. })
    ));

    let mut s_unproposed = base_submit.clone();
    s_unproposed.candidate_digest = "never_proposed".to_owned();
    assert!(matches!(
        adapter.submit(&s_unproposed).await,
        Err(TvTuneError::InvalidConfig { .. })
    ));

    let mut s_online = base_submit.clone();
    s_online.offline = false;
    assert!(matches!(
        adapter.submit(&s_online).await,
        Err(TvTuneError::InvalidConfig { .. })
    ));

    assert_eq!(executor.calls(), Vec::new());

    // 7. If executor returns auto_activate=true in payload, adapter STILL fails closed without mutating checkpoint.
    assert_eq!(
        adapter.submit(&base_submit).await,
        Err(TvTuneError::AutoReleaseForbidden)
    );
    assert_eq!(executor.calls().len(), 1);
    assert_eq!(adapter.checkpoint(), &snap_before);

    // 8. After tune.cancel, subsequent propose & submit MUST fail closed.
    adapter.cancel("halt").expect("test: cancel");
    assert!(matches!(
        adapter.submit(&base_submit).await,
        Err(TvTuneError::ExperimentCancelled { .. })
    ));
}

#[tokio::test]
async fn u23_negative_controls_reject_unknown_ops_unsafe_cli_and_corrupted_checkpoints() {
    let dir = tempdir().expect("test: tempdir");
    let executor = RecordingExecutor::default()
        .with_response(
            TvTuneOperation::Compare,
            TvTuneExecOutput {
                exit_code: 2,
                stdout: String::new(),
                stderr: "tv bench tune compare failed".to_owned(),
            },
        )
        .with_response(
            TvTuneOperation::Inspect,
            TvTuneExecOutput {
                exit_code: 0,
                stdout: r#"{"context_length": 4096}"#.to_owned(),
                stderr: String::new(),
            },
        )
        .with_response(
            TvTuneOperation::Status,
            TvTuneExecOutput {
                exit_code: 0,
                stdout: r#"{"dup": 1, "dup": 2}"#.to_owned(),
                stderr: String::new(),
            },
        );

    let mut adapter = TvTuneAdapter::create(
        dir.path(),
        "exp_sec_01",
        2,
        TvTuneGovernancePolicy::strict(),
        executor.clone(),
    )
    .expect("test: create");

    // 1. Unknown / unauthorized operations fail closed via JSON dispatcher.
    for forbidden in ["tune.activate", "tune.publish", "tune.override_rules", "tune.delete"] {
        let err = adapter
            .dispatch_json_operation(forbidden, &json!({}))
            .await
            .expect_err("test: unknown op must fail closed");
        assert!(matches!(err, TvTuneError::UnsupportedOperation { .. }));
    }

    // 2. Unredacted export rejected before executor runs.
    let err = adapter
        .export(&TvTuneExportRequest {
            run_dir: "runs/exp_sec_01".to_owned(),
            out_dir: "exports/exp_sec_01".to_owned(),
            redact: false,
        })
        .await
        .expect_err("test: redact=false forbidden");
    assert!(matches!(err, TvTuneError::UnsafeArgument { .. }));

    // 3. Shell injection and forbidden governance-bypass CLI tokens rejected before executor runs.
    for bad_path in [
        "runs/exp; rm -rf /",
        "runs/$(whoami)",
        "runs/exp --auto-activate",
        "runs/exp --bypass-gate",
        "runs/exp --no-redact",
    ] {
        let err = adapter
            .inspect(&TvTuneInspectRequest {
                run_dir: bad_path.to_owned(),
            })
            .await
            .expect_err("test: unsafe CLI argument must be rejected");
        assert!(matches!(err, TvTuneError::UnsafeArgument { .. }));
    }
    assert_eq!(executor.calls(), Vec::new());

    // 4. Executor failures never return synthetic metrics or fake PASS.
    assert!(matches!(
        adapter
            .compare(&TvTuneCompareRequest {
                run_dir: "runs/exp_sec_01".to_owned()
            })
            .await,
        Err(TvTuneError::ExecutorFailed { .. })
    ));

    // 5. Sub-1M context reported by backend fails closed on tune.inspect.
    assert!(matches!(
        adapter
            .inspect(&TvTuneInspectRequest {
                run_dir: "runs/exp_sec_01".to_owned()
            })
            .await,
        Err(TvTuneError::ContextBaselineViolation { observed: 4096, .. })
    ));

    // 6. Duplicate JSON keys in executor stdout fail closed.
    assert!(matches!(
        adapter
            .status(&TvTuneStatusRequest {
                run_dir: "runs/exp_sec_01".to_owned()
            })
            .await,
        Err(TvTuneError::ExecutorFailed { .. })
    ));

    // 7. Corrupted / duplicate-key checkpoint on disk fails closed on open_existing (never silently resets).
    fs::write(
        adapter.checkpoint_path(),
        r#"{"experiment_id":"a","experiment_id":"b"}"#,
    )
    .expect("test: write duplicate-key checkpoint");
    assert!(matches!(
        TvTuneAdapter::open_existing(dir.path(), TvTuneGovernancePolicy::strict(), executor.clone()),
        Err(TvTuneError::ArtifactCorrupted { .. })
    ));

    fs::write(adapter.checkpoint_path(), "{not-json").expect("test: write truncated checkpoint");
    assert!(matches!(
        TvTuneAdapter::open_existing(dir.path(), TvTuneGovernancePolicy::strict(), executor),
        Err(TvTuneError::ArtifactCorrupted { .. })
    ));
}
