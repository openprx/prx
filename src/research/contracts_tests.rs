#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]

use super::*;
use crate::self_system::evolution::j2_export::{
    J2ExportOptions, J2TrajectoryCandidate, PrxTrajectoryMessage, export_j2_trajectories, verify_j2_export_bundle,
};
use crate::self_system::evolution::tv_contracts::{
    SCHEMA_EVIDENCE_V1, SCHEMA_SPLIT_REGISTRY_V1, TvEvidenceAttestation, TvEvidenceExit, TvEvidenceMetrics,
    TvEvidenceOutcome, normalized_task_digest, parse_tv_evidence_v1_strict,
};

const HEX_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEX_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HEX_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const HEX_D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const COMMIT_40: &str = "0123456789abcdef0123456789abcdef01234567";

fn sample_fixture_chain() -> BTreeMap<String, Value> {
    let mut rows = BTreeMap::new();
    let component = serde_json::json!({
        "schema": "tv-prx-example/component/v1",
        "purpose": "fixture_only",
        "family": "toy_sparse_swiglu",
        "e_original": 8,
        "k": 2,
        "new_to_old": [0, 2, 4, 7],
        "old_to_new": [0, -1, 1, -1, 2, -1, -1, 3],
        "protected": [2],
        "shared_preserved": true,
        "standalone": true,
        "parent_reads": 0,
        "width_parent": 4,
        "width_child": 3,
        "channels": [[0, 1, 3], [0, 1, 3], [1, 2, 3], [0, 2, 3]],
        "layout_in": "f32_row",
        "layout_out": "f32_row",
        "tie_break": "original_id",
        "payload_sha256": "873f4c64abdaeb9ec2e4aeb1dc91db3e29f6bb3d9c788127d985c4bffb51b114",
        "tokenizer_sha256": "654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1"
    });
    let comp_sha = canonical_json_sha256(&component).expect("component digest");
    assert_eq!(
        comp_sha,
        "57fe3e1f209c010dfa4f101f1f3bb2b1c58f956b4d8f086eebbdc56f8ebabdf7"
    );
    let handoff = serde_json::json!({
        "schema": "tv-prx-example/handoff/v1",
        "purpose": "fixture_only",
        "evidence_kind": "fixture",
        "status": "simulation_only",
        "nonzero_hits": 3,
        "mask_match": true,
        "revert_match": true,
        "access_granted": true,
        "data_roles": ["train", "calibration", "dev"],
        "teacher_sha256": "f235241ec87873aed86eb48128f5acc5dfd904b82f7a2a0312a5c0ddeaa9a451",
        "teacher_tokenizer_sha256": "654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1",
        "unrecovered_sha256": "bc1c38d947cdf2b3e4a401196e4cf637756fdfcecd102c7fcd3ace288d726950",
        "negative_case_sha256": "4a564fd0dbdae3802edb008809132609ec391bf2a1c648e08b2ee398a0e593e8",
        "ablation_sha256": "3ade053180fa8f6f17f0227449f401d8cc4f47528440c0dd4323c2605f0b6b0e",
        "split_policy_sha256": "7df5caa4d361dbb029b05151fa25504e26cd89291fdbc1a27f58efabc86113d8",
        "previous_sha256": comp_sha
    });
    let handoff_sha = canonical_json_sha256(&handoff).expect("handoff digest");
    assert_eq!(
        handoff_sha,
        "c5feb78d1aef400ea0c4ce4933f6641f83783d7c26022d7152dc73694260bad9"
    );
    let recipe = serde_json::json!({
        "schema": "tv-prx-example/recipe/v1",
        "purpose": "fixture_only",
        "parameter_source_sha256": "873f4c64abdaeb9ec2e4aeb1dc91db3e29f6bb3d9c788127d985c4bffb51b114",
        "teacher_sha256": "f235241ec87873aed86eb48128f5acc5dfd904b82f7a2a0312a5c0ddeaa9a451",
        "train_tokenizer_sha256": "654a969c62ed645c366fd8f16e4f7be8721ec0a28a534519c49330cb19b03ab1",
        "train_seeds": [41, 42, 43],
        "k": 2,
        "max_ids": [0, 2, 4, 7],
        "training_subnets": [[0, 2, 4, 7], [0, 2], [2, 4, 7]],
        "heldout_ids": [2, 7],
        "trainable": ["router", "experts.down"],
        "frozen": ["backbone", "shared"],
        "uses_holdout_feedback": false,
        "stop_teacher_grad": true,
        "previous_sha256": handoff_sha
    });
    let recipe_sha = canonical_json_sha256(&recipe).expect("recipe digest");
    assert_eq!(
        recipe_sha,
        "d506cd51696c15fdbbbe4bb1c6aea1f7a1754530987a47e1264d1866b82abe7b"
    );
    let study = serde_json::json!({
        "schema": "tv-prx-example/study/v1",
        "purpose": "fixture_only",
        "seeds": [41, 42, 43],
        "split": "dev",
        "paid_allowed": false,
        "candidate_sha256": "4ade8f61bdf38a17cdbce78447b4003a77107e1a05ab191b0b38af7efdc830a2",
        "control_sha256": "8cb7aac3aa3fe9873f2c50478f1849a845ffd85aef4543ad4e45a2b5a57bd3fe",
        "projects": ["p01", "p02"],
        "backend": "cpu",
        "budget_millis": 120000,
        "lease_epoch": 2,
        "proposer": "design",
        "previous_sha256": recipe_sha
    });
    let study_sha = canonical_json_sha256(&study).expect("study digest");
    assert_eq!(
        study_sha,
        "f5cb09b90e2ae5e2678081cd988a25de4f6a9972e7ea23922e856d2a35da06cc"
    );
    let receipt = serde_json::json!({
        "schema": "tv-prx-example/receipt/v1",
        "purpose": "fixture_only",
        "candidate_sha256": "4ade8f61bdf38a17cdbce78447b4003a77107e1a05ab191b0b38af7efdc830a2",
        "control_sha256": "8cb7aac3aa3fe9873f2c50478f1849a845ffd85aef4543ad4e45a2b5a57bd3fe",
        "expected_epoch": 2,
        "observed_epoch": 2,
        "actual_backend": "cpu",
        "executed_nodes": 3,
        "spent_millis": 50000,
        "outstanding_millis": 0,
        "runner": "worker",
        "outcomes": [
            {"arm":"control","project":"p01","seed":41,"success":true},
            {"arm":"control","project":"p01","seed":42,"success":true},
            {"arm":"control","project":"p01","seed":43,"success":true},
            {"arm":"control","project":"p02","seed":41,"success":false},
            {"arm":"control","project":"p02","seed":42,"success":false},
            {"arm":"control","project":"p02","seed":43,"success":false},
            {"arm":"candidate","project":"p01","seed":41,"success":true},
            {"arm":"candidate","project":"p01","seed":42,"success":true},
            {"arm":"candidate","project":"p01","seed":43,"success":true},
            {"arm":"candidate","project":"p02","seed":41,"success":false},
            {"arm":"candidate","project":"p02","seed":42,"success":true},
            {"arm":"candidate","project":"p02","seed":43,"success":false}
        ],
        "previous_sha256": study_sha
    });
    let receipt_sha = canonical_json_sha256(&receipt).expect("receipt digest");
    assert_eq!(
        receipt_sha,
        "0ddc37979cc13c285da5f16223c7304eecf57f9fc8716a374160717f92887e39"
    );
    let verdict = serde_json::json!({
        "schema": "tv-prx-example/verdict/v1",
        "purpose": "fixture_only",
        "reviewer": "verifier",
        "decision": "SIMULATION_ONLY",
        "release_allowed": false,
        "paired_delta_numerator": 1,
        "paired_delta_denominator": 6,
        "previous_sha256": receipt_sha
    });
    rows.insert("component".to_owned(), component);
    rows.insert("handoff".to_owned(), handoff);
    rows.insert("recipe".to_owned(), recipe);
    rows.insert("study".to_owned(), study);
    rows.insert("receipt".to_owned(), receipt);
    rows.insert("verdict".to_owned(), verdict);
    rows
}

fn relink(rows: &mut BTreeMap<String, Value>) {
    for pair in CONTRACT_CHAIN_NAMES.windows(2) {
        let prev_sha = canonical_json_sha256(&rows[pair[0]]).expect("prev sha");
        rows.get_mut(pair[1])
            .expect("stage")
            .as_object_mut()
            .expect("obj")
            .insert("previous_sha256".to_owned(), Value::String(prev_sha));
    }
}

fn base_evidence(rollout_id: &str, outcome: TvEvidenceOutcome) -> TvEvidenceV1 {
    TvEvidenceV1 {
        schema_version: SCHEMA_EVIDENCE_V1.to_owned(),
        run_id: "run-b01".to_owned(),
        created_at_utc: "2026-12-15T12:00:00Z".to_owned(),
        producer_version: "prx-0.9.27".to_owned(),
        evidence_id: format!("ev-{rollout_id}"),
        rollout_id: rollout_id.to_owned(),
        root_task: "Fix sparse router mask".to_owned(),
        rollout_group_id: "grp-router-1".to_owned(),
        snapshot_id: "snap-01".to_owned(),
        patch_digest: HEX_A.to_owned(),
        repo_commit: COMMIT_40.to_owned(),
        runner_id: "runner-1".to_owned(),
        image_digest: HEX_B.to_owned(),
        suite_digest: HEX_C.to_owned(),
        expected_tests: 4,
        tests_ran: 4,
        exit: TvEvidenceExit {
            code: if matches!(outcome, TvEvidenceOutcome::AllRequiredPassed) {
                0
            } else {
                1
            },
            timed_out: false,
            signal: None,
        },
        metrics: TvEvidenceMetrics {
            wall_ms: 150.0,
            peak_rss_mib: 64.0,
        },
        resource_events: Vec::new(),
        log_digest: HEX_D.to_owned(),
        attestation: TvEvidenceAttestation {
            outcome,
            suite_intact: true,
            repo_clean: true,
        },
    }
}

#[test]
fn t_b2_01_pos_contract_chain_and_production_envelope_roundtrip() {
    let rows = sample_fixture_chain();
    let summary = verify_fixture_contract_chain(&rows).expect("valid 6-stage fixture chain");
    assert_eq!(summary.paired_delta_numerator, 1);
    assert_eq!(summary.paired_delta_denominator, 6);
    assert!(!summary.release_allowed);

    // Production envelope signs and verifies cleanly; fixture_only rejected in production.
    let prod = ProductionContractEnvelope::build(
        "tv-prx/study/v1",
        "1.0.0",
        "tenant-alpha",
        "prx-research",
        "2026-12-15T12:00:00Z",
        serde_json::json!({"study_id": "st-1", "split": "train"}),
    )
    .expect("build production envelope");
    let signed = prod
        .sign_hmac("key-1", "research-ctrl", b"unit-test-hmac-key")
        .expect("sign");
    signed.verify_hmac(b"unit-test-hmac-key").expect("verify");
    assert!(signed.verify_hmac(b"wrong-key").is_err());

    // Fixture payload rejected on production path.
    assert!(
        ProductionContractEnvelope::build(
            "tv-prx/study/v1",
            "1.0.0",
            "tenant-alpha",
            "prx-research",
            "2026-12-15T12:00:00Z",
            rows["study"].clone(),
        )
        .is_err()
    );
}

#[test]
fn t_b2_01_neg_all_28_contract_chain_mutations_rejected_with_exact_codes() {
    let base = sample_fixture_chain();
    let outcomes = base["receipt"]["outcomes"].as_array().expect("outcomes").clone();
    let mut short_outcomes = outcomes.clone();
    short_outcomes.pop();
    let mut dup_outcomes = short_outcomes.clone();
    dup_outcomes.push(outcomes[0].clone());

    let mutations: Vec<(&str, &str, Value, &str)> = vec![
        ("component", "new_to_old", serde_json::json!([0, 2, 2, 7]), "DUPLICATE"),
        (
            "component",
            "old_to_new",
            serde_json::json!([0, 0, 0, 0, 0, 0, 0, 0]),
            "INVERSE",
        ),
        ("component", "protected", serde_json::json!([5]), "PROTECTED"),
        ("component", "k", serde_json::json!(5), "ROUTING"),
        ("component", "parent_reads", serde_json::json!(1), "STANDALONE"),
        (
            "component",
            "channels",
            serde_json::json!([[0, 1, 2, 4], [0, 1, 2, 4], [0, 1, 2, 4], [0, 1, 2, 4]]),
            "CHANNELS",
        ),
        ("handoff", "nonzero_hits", serde_json::json!(0), "HANDOFF"),
        (
            "handoff",
            "data_roles",
            serde_json::json!(["train", "dev", "sealed"]),
            "LEAK",
        ),
        ("handoff", "revert_match", serde_json::json!(false), "HANDOFF"),
        (
            "recipe",
            "parameter_source_sha256",
            serde_json::json!("e".repeat(64)),
            "BINDING",
        ),
        (
            "recipe",
            "train_tokenizer_sha256",
            serde_json::json!("a".repeat(64)),
            "TOKENIZER",
        ),
        ("recipe", "heldout_ids", serde_json::json!([2, 0]), "HELDOUT"),
        (
            "recipe",
            "training_subnets",
            serde_json::json!([[0, 2, 4, 7], [0, 7]]),
            "SUBNET",
        ),
        ("recipe", "trainable", serde_json::json!(["backbone"]), "ALIAS"),
        ("recipe", "uses_holdout_feedback", serde_json::json!(true), "TEACHER"),
        ("study", "paid_allowed", serde_json::json!(true), "STUDY"),
        (
            "study",
            "control_sha256",
            base["study"]["candidate_sha256"].clone(),
            "SELF_COMPARISON",
        ),
        ("receipt", "outcomes", Value::Array(short_outcomes), "PAIR_SET"),
        ("receipt", "outcomes", Value::Array(dup_outcomes), "PAIR_SET"),
        ("receipt", "observed_epoch", serde_json::json!(3), "STALE"),
        ("receipt", "actual_backend", serde_json::json!("cuda"), "BACKEND"),
        (
            "receipt",
            "outstanding_millis",
            base["study"]["budget_millis"].clone(),
            "BUDGET",
        ),
        (
            "receipt",
            "candidate_sha256",
            serde_json::json!("d".repeat(64)),
            "CANDIDATE",
        ),
        ("verdict", "reviewer", base["receipt"]["runner"].clone(), "REVIEW"),
        ("verdict", "release_allowed", serde_json::json!(true), "RELEASE"),
        ("verdict", "paired_delta_numerator", serde_json::json!(10), "AGGREGATE"),
        ("verdict", "unknown", serde_json::json!(1), "FIELDS"),
        ("verdict", "previous_sha256", serde_json::json!("0".repeat(64)), "CHAIN"),
    ];
    assert_eq!(mutations.len(), 28);
    for (stage, field, val, expected_code) in mutations {
        let mut mutated = base.clone();
        mutated
            .get_mut(stage)
            .expect("stage")
            .as_object_mut()
            .expect("obj")
            .insert(field.to_owned(), val);
        if expected_code != "CHAIN" {
            relink(&mut mutated);
        }
        let err = verify_fixture_contract_chain(&mutated)
            .expect_err(&format!("expected rejection `{expected_code}` for {stage}.{field}"));
        assert_eq!(
            err.to_string(),
            expected_code,
            "wrong rejection for {stage}.{field}: {err}"
        );
    }
}

#[test]
fn b01_to_b07_and_b10_counterexamples_all_closed() {
    let key = b"split-registry-signing-key";
    let reg_entry = TvSplitRegistryEntryV1 {
        schema_version: SCHEMA_SPLIT_REGISTRY_V1.to_owned(),
        split_group_id: "grp-router-1".to_owned(),
        source_id: "src-1".to_owned(),
        repo_commit: COMMIT_40.to_owned(),
        root_task: "Fix sparse router mask".to_owned(),
        normalized_digest: normalized_task_digest("Fix sparse router mask"),
        split: TvSplitKind::Train,
        derived_from_patch: None,
    };
    let signed_reg = SignedSplitRegistry::sign(vec![reg_entry.clone()], "k1", "governance", key).expect("sign reg");

    // B01: repo_clean=false -> quarantine (never reward=1.0).
    let mut ev_dirty = base_evidence("ro-dirty", TvEvidenceOutcome::AllRequiredPassed);
    ev_dirty.attestation.repo_clean = false;
    let rew_dirty = evaluate_reward_truth_v2_1(&ev_dirty, false);
    assert!(!rew_dirty.evidence_valid);
    assert_eq!(rew_dirty.total, None);

    // B02: exit 137 / signal 9 without attributed OOM -> quarantined (reward=None).
    let mut ev_137 = base_evidence("ro-137", TvEvidenceOutcome::AssertionFailed);
    ev_137.exit.code = 137;
    ev_137.exit.signal = Some(9);
    let rew_137 = evaluate_reward_truth_v2_1(&ev_137, false);
    assert!(!rew_137.evidence_valid);
    assert_eq!(rew_137.total, None);
    assert_eq!(rew_137.reason, "quarantined_exit_137_unattributed_oom");

    // B03: strict round-trip rejects unknown fields, duplicate keys, missing snapshot_id.
    let valid_ev = base_evidence("ro-ok", TvEvidenceOutcome::AllRequiredPassed);
    let serialized = serde_json::to_string(&valid_ev).expect("serialize");
    let parsed = parse_tv_evidence_v1_strict(&serialized).expect("roundtrip");
    assert_eq!(parsed, valid_ev);
    let with_unknown = serialized.replacen('{', "{\"extra_field\":1,", 1);
    assert!(parse_tv_evidence_v1_strict(&with_unknown).is_err());
    let with_dup = serialized.replacen('{', "{\"run_id\":\"dup\",", 1);
    assert!(parse_tv_evidence_v1_strict(&with_dup).is_err());
    let mut missing_snap = serde_json::to_value(&valid_ev).expect("val");
    missing_snap.as_object_mut().expect("obj").remove("snapshot_id");
    assert!(parse_tv_evidence_v1_strict(&missing_snap.to_string()).is_err());

    // B04: exact 1-to-1 join — same root with 1 positive + 1 negative yields exact 1 kept positive row!
    let pos_key = ExactJoinKey {
        tenant: "t1".to_owned(),
        run_id: "run-b01".to_owned(),
        root_task: "Fix sparse router mask".to_owned(),
        rollout_id: "ro-pos".to_owned(),
        attempt: 1,
        sample_id: "samp-pos".to_owned(),
        snapshot_id: "snap-01".to_owned(),
        split: TvSplitKind::Train,
    };
    let neg_key = ExactJoinKey {
        rollout_id: "ro-neg".to_owned(),
        sample_id: "samp-neg".to_owned(),
        ..pos_key.clone()
    };
    let rec = reconcile_exact_join(
        &[
            KeyedTrajectoryRow {
                join_key: pos_key.clone(),
                content_digest: HEX_A.to_owned(),
                body_preview: "clean fix".to_owned(),
            },
            KeyedTrajectoryRow {
                join_key: neg_key.clone(),
                content_digest: HEX_B.to_owned(),
                body_preview: "failed fix".to_owned(),
            },
        ],
        &[
            KeyedEvidenceRow {
                join_key: pos_key.clone(),
                step_status: "completed".to_owned(),
                evidence: base_evidence("ro-pos", TvEvidenceOutcome::AllRequiredPassed),
            },
            KeyedEvidenceRow {
                join_key: neg_key.clone(),
                step_status: "completed".to_owned(),
                evidence: base_evidence("ro-neg", TvEvidenceOutcome::AssertionFailed),
            },
        ],
        Some((&signed_reg, key)),
        &BTreeSet::new(),
        false,
    )
    .expect("b04 reconcile");
    assert_eq!(rec.kept_positive_rft.len(), 1);
    assert_eq!(rec.kept_positive_rft[0].join_key.sample_id, "samp-pos");
    assert_eq!(rec.kept_rl.len(), 2);

    // B05 + B06 + B07 on J2 exporter:
    let tmp = tempfile::tempdir().expect("tempdir");
    let msgs = vec![
        PrxTrajectoryMessage {
            role: "user".to_owned(),
            content: "fix mask".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        },
        PrxTrajectoryMessage {
            role: "assistant".to_owned(),
            content: "done".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        },
    ];
    let good_cand = J2TrajectoryCandidate {
        sample_id: "s-good".to_owned(),
        repo_id: "r1".to_owned(),
        task_family: "code".to_owned(),
        group_id: "grp-router-1".to_owned(),
        time_bucket: "2026-12-15".to_owned(),
        split: "train".to_owned(),
        approved: true,
        verified: true,
        messages: msgs.clone(),
        recovery_summary: None,
        metadata: BTreeMap::new(),
        interrupted: false,
        root_task: Some("Fix sparse router mask".to_owned()),
        repo_commit: Some(COMMIT_40.to_owned()),
        derived_from_patch: None,
    };
    let sealed_cand = J2TrajectoryCandidate {
        sample_id: "s-sealed".to_owned(),
        split: "sealed_test".to_owned(),
        group_id: "grp-sealed".to_owned(),
        root_task: Some("Secret blind eval".to_owned()),
        ..good_cand.clone()
    };
    let unregistered_cand = J2TrajectoryCandidate {
        sample_id: "s-unreg".to_owned(),
        group_id: "grp-unregistered".to_owned(),
        root_task: Some("Unregistered task".to_owned()),
        ..good_cand.clone()
    };
    let opts_run1 = J2ExportOptions {
        target_split: "train".to_owned(),
        strict_v2_1_splits: true,
        run_id: Some("run-001".to_owned()),
        required_split_registry: Some(vec![reg_entry.clone()]),
        ..J2ExportOptions::default()
    };
    let rep1 = export_j2_trajectories(
        tmp.path(),
        &[good_cand, sealed_cand.clone(), unregistered_cand],
        &opts_run1,
    )
    .expect("run-001 export");
    assert_eq!(rep1.exported, 1);
    assert_eq!(rep1.rejected_blind_or_leak, 2);
    assert!(rep1.jsonl_path.starts_with(tmp.path().join("run-001")));
    let m1 = verify_j2_export_bundle(&rep1.jsonl_path, &rep1.manifest_path).expect("verify run-001");
    assert_eq!(m1.sample_count, 1);
    assert_eq!(m1.run_id.as_deref(), Some("run-001"));

    // B06: all-negative rerun writes a fresh empty manifest in isolated run-002 (never reads run-001).
    let opts_run2 = J2ExportOptions {
        run_id: Some("run-002".to_owned()),
        ..opts_run1
    };
    let rep2 = export_j2_trajectories(tmp.path(), &[sealed_cand], &opts_run2).expect("run-002 empty export");
    assert_eq!(rep2.exported, 0);
    assert!(rep2.jsonl_path.starts_with(tmp.path().join("run-002")));
    let m2 = verify_j2_export_bundle(&rep2.jsonl_path, &rep2.manifest_path).expect("verify empty run-002");
    assert_eq!(m2.sample_count, 0);
    assert_eq!(m2.run_id.as_deref(), Some("run-002"));

    // B07: unregistered root_task rejected by signed split registry.
    assert!(
        signed_reg
            .require_registered(key, "Totally unregistered root", "grp-unknown", TvSplitKind::Train)
            .is_err()
    );

    // B10: skipped step and sealed leakage sentinel both rejected!
    let skipped_err = reconcile_exact_join(
        &[KeyedTrajectoryRow {
            join_key: pos_key.clone(),
            content_digest: HEX_A.to_owned(),
            body_preview: "clean".to_owned(),
        }],
        &[KeyedEvidenceRow {
            join_key: pos_key.clone(),
            step_status: "skipped".to_owned(),
            evidence: base_evidence("ro-pos", TvEvidenceOutcome::AllRequiredPassed),
        }],
        None,
        &BTreeSet::new(),
        false,
    );
    assert!(skipped_err.is_err());

    let leak_err = reconcile_exact_join(
        &[KeyedTrajectoryRow {
            join_key: pos_key.clone(),
            content_digest: HEX_A.to_owned(),
            body_preview: "contains SEALED_CANARY_9911".to_owned(),
        }],
        &[KeyedEvidenceRow {
            join_key: pos_key,
            step_status: "completed".to_owned(),
            evidence: base_evidence("ro-pos", TvEvidenceOutcome::AllRequiredPassed),
        }],
        None,
        &BTreeSet::from(["SEALED_CANARY_9911".to_owned()]),
        false,
    );
    assert!(leak_err.is_err());
}
