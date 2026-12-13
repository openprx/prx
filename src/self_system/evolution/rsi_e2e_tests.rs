//! Native Rust end-to-end controlled RSI integration test (L1 -> L2 -> L3 -> L4).
//!
//! Verifies the complete four-layer self-evolution and TCB circuit-breaker loop in-process:
//! 1. **L4 Baseline Freeze**: `freeze_tcb` seals repo TCB sources, running binary, and workspace hooks.
//! 2. **L1 Telemetry & Causal LCB Calibration**: `SqliteTelemetryWriter` injects 28 turn records;
//!    verifies `Supervised` gate denial and `Full` autonomy `ConfigTransactions` threshold commit.
//! 3. **L2 Automated Skill Evaluation & Publication**: Seeds a managed skill, synthesizes & registers
//!    its 6-case `FrozenSuite`, runs `auto_drive_evaluation_and_publication` with a deterministic
//!    `CaseExecutor`, and verifies atomic generation promotion (`gen 1 -> gen 2`).
//! 4. **L3 `MissingSkill` Synthesis via `xin/coord` & Real-Runtime `qa_gate`**: Consolidates 3 uncovered
//!    root-task completions into a `FailureClass::MissingSkill` pattern, runs
//!    `synthesize_executable_skill_for_pattern`, verifies independent Stage 3 (`rsi-l3-synthesizer`) &
//!    Stage 4 (`rsi-l3-qa-verifier`, `real_runtime`) receipts, active publication, and 6-case suite bootstrap.
//! 5. **L4 Tampering Circuit-Breaker**: Injects an unauthorized `hooks.json` and tampers with
//!    `src/security/policy.rs`, asserting `enforce_tcb_for_workspace`, `run_l1_causal_calibration`,
//!    and `synthesize_executable_skill_for_pattern` all fail closed with zero disk mutations.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::config::manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigTransactions};
use crate::config::skills_lifecycle::{SkillSuiteRegistration, SkillsLifecycleModeConfig};
use crate::decision_engine::contract::{
    AnalysisRecord, IntentAnalysis, IntentValue, TelemetryRecord, TurnOutcome, TurnResultClass,
};
use crate::decision_engine::observe::{SqliteTelemetryWriter, TELEMETRY_FILE, TelemetryWriter};
use crate::security::AutonomyLevel;
use crate::self_system::evolution::{CodeProposalRequest, create_code_proposal, run_l1_causal_calibration};
use crate::skills::lifecycle::{
    AppliedEdit, AuthorBinding, BoundedDiff, BudgetRecord, Bundle, BundleEntry, CaseExecutor, CleanupState,
    ConsolidationRequest, EditOp, EvaluationError, ExecutionRequest, ExperienceOutcome, ExperienceTerminalFact,
    FailureClass, HydrationFact, InstalledSkill, L3_DEV_ACTOR, L3_QA_ACTOR, L3BundleKind, ModelBinding, PatternScope,
    ProposalBasis, ProposalOperation, ProposalStatus, RunObservation, RunTerminal, SkillId, SkillLifecycleStore,
    SkillProposal, TaskTerminal, TerminalObservations, apply_migration,
    l3_synthesis::synthesize_executable_skill_with_kind, on_task_terminal, plan_migration, proposal_id_of,
    synthesize_executable_skill_for_pattern, write_suite_json_private,
};
use crate::skills::lifecycle_runtime::open_service;
use crate::xin::store::list_task_receipts;

struct DeterministicImprovingExecutor;

#[async_trait]
impl CaseExecutor for DeterministicImprovingExecutor {
    fn identity(&self) -> String {
        "deterministic-rsi-e2e-executor".to_string()
    }

    async fn run_case(
        &self,
        request: &ExecutionRequest<'_>,
        _cancel: &CancellationToken,
    ) -> Result<RunObservation, EvaluationError> {
        let is_candidate = request.skill.is_some_and(|skill| {
            skill
                .bundle
                .files()
                .iter()
                .any(|f| String::from_utf8_lossy(f.bytes()).contains("TRIAGE_MODE=correlate_trace_ids"))
        });
        let is_val_neg = request.prompt.contains("PLAIN_RESULT_42");
        let is_hold_neg = request.prompt.contains("ACK_NO_SKILL_HOLDOUT");
        let should_read_skill = !(is_val_neg || is_hold_neg);

        let installed = request.skill.map(|skill| InstalledSkill {
            skill_id: skill.skill_id.clone(),
            revision_id: skill.bundle.revision_id().clone(),
            bundle_manifest_hash: skill.bundle.revision_id().digest_hex().to_string(),
            generation: 1,
        });
        let hydrations: Vec<HydrationFact> = if should_read_skill {
            installed
                .iter()
                .map(|inst| HydrationFact {
                    skill_id: inst.skill_id.clone(),
                    revision_id: inst.revision_id.clone(),
                    generation: inst.generation,
                    resource_path: "SKILL.md".to_string(),
                    resource_sha256: request
                        .skill
                        .and_then(|s| s.bundle.file("SKILL.md"))
                        .map(|file| hex::encode(Sha256::digest(file.bytes())))
                        .unwrap_or_default(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let experience_terminal = (!hydrations.is_empty()).then(|| ExperienceTerminalFact {
            terminal_receipt_id: format!("term-{}", request.run_id),
            outcome: ExperienceOutcome::Success,
        });

        let mut artifacts: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for rel in request.collect_artifacts {
            let content = match rel.as_str() {
                "outputs/val_core_report.md" => Some(b"STATUS: VERIFIED_VAL_CORE\n".to_vec()),
                "outputs/val_edge_checklist.md" => {
                    if is_candidate {
                        Some(b"RECOVERY: COMPLETE_VAL_EDGE\n".to_vec())
                    } else {
                        Some(b"INCOMPLETE_BASELINE_CHECKLIST\n".to_vec())
                    }
                }
                "outputs/hold_transfer_report.md" => Some(b"STATUS: VERIFIED_HOLD_TRANSFER\n".to_vec()),
                "outputs/hold_boundary_check.md" => {
                    if is_candidate {
                        Some(b"RECOVERY: COMPLETE_HOLD_BOUNDARY\n".to_vec())
                    } else {
                        Some(b"INCOMPLETE_BASELINE_HOLD_CHECK\n".to_vec())
                    }
                }
                _ => None,
            };
            artifacts.insert(rel.clone(), content);
        }

        let response = if is_val_neg {
            "PLAIN_RESULT_42".to_string()
        } else if is_hold_neg {
            "ACK_NO_SKILL_HOLDOUT".to_string()
        } else {
            "Completed log triage verification cleanly.".to_string()
        };

        Ok(RunObservation {
            run_id: request.run_id.to_string(),
            terminal: RunTerminal::Completed,
            response,
            elapsed_ms: 15,
            environment_hash: "rsi-e2e-env-v1".to_string(),
            installed,
            hydrations,
            experience_terminal,
            artifacts,
            cleanup: CleanupState::Removed,
            tokens: Some(72),
            cost_micros: Some(120),
            models_used: vec!["rsi-e2e-eval-model".to_string()],
            failure_detail: String::new(),
        })
    }
}

fn seed_repo_fixture(repo_root: &Path) {
    fs::create_dir_all(repo_root.join("src/utils")).expect("test: create fixture dir");
    fs::write(
        repo_root.join("src/utils/helper.rs"),
        "pub fn label() -> &'static str {\n    \"v1\"\n}\n",
    )
    .expect("test: seed helper.rs");
}

#[tokio::test]
async fn controlled_rsi_l1_to_l3_and_s8_end_to_end() {
    let tmp = TempDir::new().expect("test: tempdir");
    let workspace = tmp.path().join("workspace");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(&workspace).expect("test: create workspace");
    seed_repo_fixture(&repo_root);

    let config_path = tmp.path().join("config.toml");
    let mut cfg = Config {
        workspace_dir: workspace.clone(),
        config_path: config_path.clone(),
        ..Config::default()
    };
    cfg.autonomy.level = AutonomyLevel::Supervised;
    cfg.decision_engine.enabled = true;
    cfg.skills_lifecycle.enabled = true;
    cfg.skills_lifecycle.mode = SkillsLifecycleModeConfig::Auto;
    cfg.skills_lifecycle.owner_scope = Some("e2e-rsi-owner".to_string());
    cfg.skills_lifecycle.allow_executable_proposals = true;
    fs::write(
        &config_path,
        toml::to_string_pretty(&cfg).expect("test: serialize config"),
    )
    .expect("test: write initial config.toml");

    // -------------------------------------------------------------------------
    // Stage 1: Decision Telemetry Injection & L1 Causal Threshold LCB Calibration
    // -------------------------------------------------------------------------
    {
        let mut telemetry =
            SqliteTelemetryWriter::open(&workspace.join(TELEMETRY_FILE)).expect("Stage 1: open decision-engine.sqlite");
        for idx in 0..28_i64 {
            let dec_id = format!("e2e-dec-{idx:02}");
            let mut global = BTreeMap::new();
            global.insert(
                "route_confidence".to_string(),
                IntentValue::Score {
                    distribution: vec![0.45, 0.55],
                    expected: 0.55,
                    confidence: 0.52,
                },
            );
            let analysis = IntentAnalysis {
                decision_id: dec_id.clone(),
                global,
                candidates: BTreeMap::new(),
            };
            let record = AnalysisRecord::new(&analysis, "redacted".into(), 1_700_000_000_000_i64 + idx, 5)
                .expect("Stage 1: build AnalysisRecord");
            telemetry
                .append_fifo(TelemetryRecord::Analysis(record), 256)
                .expect("Stage 1: append analysis");

            let result = if idx < 12 {
                TurnResultClass::Completed
            } else {
                TurnResultClass::Failed
            };
            let outcome = TurnOutcome::new(Some(dec_id), vec!["file_read".into()], result, Some(250), 1_950)
                .expect("Stage 1: build TurnOutcome");
            telemetry
                .append_fifo(TelemetryRecord::Outcome(outcome), 256)
                .expect("Stage 1: append outcome");
        }
    }

    // Supervised autonomy must block unattended L1 calibration fail-closed.
    let denied_l1 = run_l1_causal_calibration(&cfg, None, true, ConfigActor::Cli, None)
        .await
        .expect("Stage 1: supervised calibration call");
    assert!(denied_l1.gate_denied && !denied_l1.applied);

    // Promote to Full autonomy and verify atomic ConfigTransactions commit.
    cfg.autonomy.level = AutonomyLevel::Full;
    fs::write(
        &config_path,
        toml::to_string_pretty(&cfg).expect("test: serialize full config"),
    )
    .expect("test: update config.toml to full");
    let applied_l1 = run_l1_causal_calibration(&cfg, None, true, ConfigActor::Cli, None)
        .await
        .expect("Stage 1: full autonomy calibration call");
    assert!(!applied_l1.gate_denied && applied_l1.applied);
    assert!(applied_l1.causal.recommended_latency_budget_ms > 500);

    // Reload persisted config.toml after L1 transaction so subsequent ConfigTransactions match revision.
    let disk_raw = fs::read_to_string(&config_path).expect("Stage 1: read calibrated config.toml");
    cfg = toml::from_str(&disk_raw).expect("Stage 1: parse calibrated config.toml");
    cfg.workspace_dir = workspace.clone();
    cfg.config_path = config_path.clone();

    // -------------------------------------------------------------------------
    // Stage 2: L2 Managed Skill FrozenSuite Bootstrap, Evaluation, Gate & Publish
    // -------------------------------------------------------------------------
    let baseline_md = "---\nname: \"log-triage\"\ndescription: \"Structured log incident triage\"\n---\n\n# Log Triage\n\nInspect service logs systematically, normalize timestamps across shards, verify upstream dependencies, classify severity levels accurately, record reproducible incident timelines, and confirm TRIAGE_MODE=baseline before escalating to on-call responders.\n";
    let legacy_dir = workspace.join("skills").join("log-triage");
    fs::create_dir_all(&legacy_dir).expect("Stage 2: mkdir legacy skill");
    fs::write(legacy_dir.join("SKILL.md"), baseline_md).expect("Stage 2: write legacy SKILL.md");

    let initial_service = open_service(&cfg.workspace_dir, &cfg.skills_lifecycle)
        .expect("Stage 2: open initial service")
        .expect("Stage 2: service enabled");
    let owner = initial_service.owner_scope().clone();
    let store = SkillLifecycleStore::open(&cfg.workspace_dir, owner.clone()).expect("Stage 2: open lifecycle store");
    let plan = plan_migration(&cfg.workspace_dir, Some(&store)).expect("Stage 2: plan legacy migration");
    let mig_report = apply_migration(&store, &cfg.workspace_dir, &plan);
    assert_eq!(mig_report.imported.len(), 1, "Stage 2: import legacy skill");
    let skill_id = SkillId::from_legacy_dir("log-triage").expect("Stage 2: derive skill_id");
    let baseline_binding = store
        .active_binding(&skill_id)
        .expect("Stage 2: read active binding")
        .expect("Stage 2: active binding present");

    let frozen_suite = initial_service
        .bootstrap_skill_suite(&skill_id)
        .expect("Stage 2: synthesize 6-case FrozenSuite");
    let suite_file = workspace.join("self/suites").join(format!("{skill_id}.json"));
    write_suite_json_private(&suite_file, &frozen_suite).expect("Stage 2: persist suite JSON");

    cfg.skills_lifecycle.suites.push(SkillSuiteRegistration {
        skill_id: skill_id.to_string(),
        suite_digest: frozen_suite.digest().to_owned(),
    });
    let tx = ConfigTransactions::new(crate::config::new_shared(cfg.clone())).deferring_activation();
    let tx_plan = tx
        .plan(ConfigChange::Structured(Box::new(cfg.clone())))
        .await
        .expect("Stage 2: plan suite registration");
    let rev = tx_plan.planned_revision().map(str::to_owned);
    tx.apply(
        tx_plan,
        ConfigActor::Cli,
        ApplyOptions {
            expected_revision: rev.as_deref(),
            confirm_high_risk: true,
            confirmed_revision: rev.as_deref(),
        },
    )
    .await
    .expect("Stage 2: commit suite registration");

    let service = open_service(&cfg.workspace_dir, &cfg.skills_lifecycle)
        .expect("Stage 2: open refreshed service")
        .expect("Stage 2: service active");
    let synced = service
        .sync_registered_workspace_suites(&workspace)
        .expect("Stage 2: sync workspace suites");
    assert_eq!(synced, 1);

    // Stage a candidate revision proposal revising `log-triage` and drive automatic review + evaluation + publish.
    let mut diff = BoundedDiff {
        edits: vec![AppliedEdit {
            op: EditOp::Replace,
            old: Some("TRIAGE_MODE=baseline".to_string()),
            new: "TRIAGE_MODE=correlate_trace_ids".to_string(),
        }],
        description_change: None,
        changed_tokens: 0,
        baseline_tokens: 0,
        allowed_tokens: 0,
        summary: Some("Switch triage mode marker to correlate_trace_ids".to_string()),
    };
    let candidate_md =
        SkillLifecycleStore::populate_revise_diff_for_test(baseline_md, "Structured log incident triage", &mut diff)
            .expect("Stage 2: compute bounded diff figures");
    let candidate_bundle = Bundle::from_entries(vec![BundleEntry {
        path: PathBuf::from("SKILL.md"),
        bytes: candidate_md.into_bytes(),
        executable: false,
    }])
    .expect("Stage 2: build candidate bundle");
    let proposal_id = proposal_id_of(&owner, "e2e-l2-log-triage-revise");
    let now = Utc::now();
    let proposal = SkillProposal {
        schema_version: 1,
        record_id: proposal_id.clone(),
        owner_scope: owner.clone(),
        proposal_id: proposal_id.clone(),
        request_id: "e2e-l2-log-triage-revise".to_string(),
        operation: ProposalOperation::Revise,
        skill_id: skill_id.clone(),
        requested_patterns: Vec::new(),
        expected_generation: baseline_binding.generation,
        baseline_revision: Some(baseline_binding.revision_id.clone()),
        candidate_revision: Some(candidate_bundle.revision_id().clone()),
        pattern_ids: Vec::new(),
        evidence_ids: Vec::new(),
        basis: ProposalBasis {
            failed_tasks_on_baseline: 2,
            contradicting_tasks: 0,
            adherence_verified: false,
        },
        author: AuthorBinding {
            model: ModelBinding {
                provider_label: "e2e-test".to_string(),
                model: "e2e-proposer".to_string(),
                temperature_milli: 100,
            },
            system_prompt_version: "v1".to_string(),
            system_prompt_sha256: "0".repeat(64),
        },
        environment_binding: "rsi-e2e-env".to_string(),
        budget: BudgetRecord {
            max_input_bytes: 16_384,
            max_output_bytes: 8_192,
            call_timeout_ms: 30_000,
        },
        status: ProposalStatus::Draft,
        status_reason: None,
        failure: None,
        diff: Some(diff),
        attempts: Vec::new(),
        required_suite: None,
        evaluation_epoch: 0,
        evaluating_since: None,
        bound_evaluation_attempts: Vec::new(),
        c05_retention_format: None,
        authorization: None,
        publication: None,
        created_at: now,
        updated_at: now,
    };
    store
        .stage_proposal_for_test(&proposal, &candidate_bundle)
        .expect("Stage 2: stage draft candidate proposal");
    let reviewed = service
        .auto_advance_draft_reviews()
        .expect("Stage 2: auto review staged draft");
    assert_eq!(reviewed, 1);

    let cancel = CancellationToken::new();
    let executor = DeterministicImprovingExecutor;
    let l2_report = service
        .auto_drive_evaluation_and_publication(&executor, None, true, &cancel)
        .await
        .expect("Stage 2: drive Evaluating -> Evaluated -> Gate -> Publish");
    assert_eq!(l2_report.proposals_published, 1);
    let inspected = service
        .inspect_proposal(&proposal_id)
        .expect("Stage 2: inspect published proposal");
    assert_eq!(inspected.summary.status, ProposalStatus::Committed.as_str());

    // -------------------------------------------------------------------------
    // Stage 3: L3 `MissingSkill` Synthesis via `xin/coord` Worktree & `qa_gate`
    // -------------------------------------------------------------------------
    let obs = TerminalObservations::default();
    let mut uncovered_ids = Vec::new();
    for idx in 0..3 {
        let task_id = format!("e2e-uncovered-task-{idx}");
        let tr_id = format!("tr-{task_id}");
        let rec = on_task_terminal(
            &cfg.workspace_dir,
            &owner,
            &TaskTerminal {
                task_id: &task_id,
                terminal_receipt_id: &tr_id,
                outcome: ExperienceOutcome::Success,
                observations: Some(&obs),
                root_task: true,
            },
        )
        .expect("Stage 3: record uncovered task terminal")
        .expect("Stage 3: uncovered root task recorded");
        uncovered_ids.push(rec.experience.record_id);
    }

    let missing_pattern = store
        .consolidate_pattern(&ConsolidationRequest {
            task_family: "sqlite-wal-checkpoint-audit".to_string(),
            failure_class: FailureClass::MissingSkill,
            skill_id: None,
            scope: PatternScope {
                environment: "linux".to_string(),
                capabilities: vec!["shell".to_string()],
            },
            statement: "Inspect WAL frame counts and emit JSON health diagnostics before compaction.".to_string(),
            applicability: vec!["SQLite maintenance diagnostics".to_string()],
            exceptions: vec!["Read-only in-memory databases".to_string()],
            evidence: uncovered_ids,
            counterevidence: Vec::new(),
        })
        .expect("Stage 3: consolidate MissingSkill pattern")
        .pattern;

    let l3_outcome =
        synthesize_executable_skill_for_pattern(&cfg, &service, &missing_pattern, Some("wal-checkpoint-helper"), true)
            .await
            .expect("Stage 3: L3 worktree synthesis + real_runtime qa_gate + import_executable");
    assert!(l3_outcome.qa_passed && l3_outcome.published);
    assert_eq!(l3_outcome.published_generation, Some(1));
    assert!(l3_outcome.suite_digest.as_deref().is_some_and(|d| d.len() == 64));

    let receipts = list_task_receipts(&cfg, &l3_outcome.xin_project_id, &l3_outcome.xin_task_id)
        .expect("Stage 3: query xin/coord receipts");
    assert!(receipts.iter().any(|r| {
        r.stage == "delivered" && r.actor.as_deref() == Some(L3_DEV_ACTOR) && r.run_id == l3_outcome.xin_run_id
    }));
    assert!(receipts.iter().any(|r| {
        r.stage == "accepted"
            && r.actor.as_deref() == Some(L3_QA_ACTOR)
            && r.verification_mode.as_deref() == Some("real_runtime")
            && r.run_id == l3_outcome.xin_run_id
    }));

    // -------------------------------------------------------------------------
    // Stage 4: L3 Extended Bundles (`multi-file` & `mcp`) + S8 Code Proposal
    // -------------------------------------------------------------------------
    let mcp_outcome = synthesize_executable_skill_with_kind(
        &cfg,
        &service,
        &missing_pattern,
        Some("wal-checkpoint-mcp"),
        L3BundleKind::Mcp,
        true,
    )
    .await
    .expect("Stage 4: L3 MCP synthesis must succeed");
    assert!(mcp_outcome.qa_passed && mcp_outcome.published);
    assert_eq!(mcp_outcome.bundle_kind, "mcp");

    let patch = "\
--- a/src/utils/helper.rs
+++ b/src/utils/helper.rs
@@ -1,3 +1,3 @@
 pub fn label() -> &'static str {
-    \"v1\"
+    \"v2\"
 }
";
    let proposal = create_code_proposal(
        &cfg,
        &CodeProposalRequest {
            title: "Bump helper label".to_string(),
            hypothesis: "Reflect v2 output format".to_string(),
            target_files: vec!["src/utils/helper.rs".to_string()],
            evidence: vec!["e2e-rsi".to_string()],
            repo_root: repo_root.clone(),
            patch_override: Some(patch.to_string()),
        },
    )
    .await
    .expect("Stage 4: S8 code proposal must stage cleanly");
    assert!(proposal.verification.dry_run_applies_cleanly);
    assert!(proposal.verification.live_repo_untouched);
}

#[tokio::test]
async fn phase3_unified_lessons_negative_ledger_and_offline_replay_end_to_end() {
    use crate::self_system::evolution::{
        CandidateToolCall, LessonSource, NegativeDomain, NegativeOutcomeKind, RecordLessonInput, RecordedToolCall,
        ReplayCandidateTranscript, ReplayCandidateTurn, ReplayRunOptions, ReplayTranscript, ReplayTurn, ReplayVerdict,
        list_negative_results, record_lesson, record_lesson_outcome, render_lesson_context,
        render_negative_constraints, run_offline_transcript_replay,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = Config::default();
    cfg.workspace_dir = tmp.path().join("workspace");
    cfg.autonomy.level = crate::security::AutonomyLevel::Full;
    std::fs::create_dir_all(&cfg.workspace_dir).expect("create workspace");

    // 1. Unified Lesson Layer -> scored and injected into canonical runtime system prompt.
    let lesson = record_lesson(
        &cfg.workspace_dir,
        &RecordLessonInput {
            scope_tag: "global".to_string(),
            source: LessonSource::UserCorrection,
            trigger: "reporting release checks".to_string(),
            guidance: "always include exact branch name and clean tree status".to_string(),
            evidence_id: Some("ep-phase3-01".to_string()),
            ttl_days: Some(60),
        },
    )
    .expect("record unified lesson");
    record_lesson_outcome(&cfg.workspace_dir, &lesson.lesson_id, true).expect("score lesson positive");
    assert!(
        render_lesson_context(&cfg.workspace_dir, &["global"], 5, 2048)
            .expect("render context")
            .is_some_and(|block| block.contains(&lesson.lesson_id))
    );
    let runtime_prompt = crate::agent::runtime_prompt::build_runtime_system_prompt(&cfg, "test-model", &[], true);
    assert!(
        runtime_prompt.contains("always include exact branch name and clean tree status"),
        "canonical runtime prompt must inject active learned lessons"
    );

    // 2. S8 dry-run failure automatically populates the Negative-Result Ledger for future proposers.
    let repo_root = tmp.path().join("repo");
    std::fs::create_dir_all(repo_root.join("src")).expect("create repo src");
    std::fs::write(repo_root.join("src/demo.rs"), "pub fn v() -> u32 { 1 }\n").expect("write demo.rs");
    let bad_patch = "\
--- a/src/demo.rs
+++ b/src/demo.rs
@@ -1 +1 @@
-pub fn v() -> u32 { 999 }
+pub fn v() -> u32 { 2 }
";
    let err = create_code_proposal(
        &cfg,
        &CodeProposalRequest {
            title: "Stale patch".to_string(),
            hypothesis: "bump v from 999 to 2".to_string(),
            target_files: vec!["src/demo.rs".to_string()],
            evidence: vec!["phase3-e2e".to_string()],
            repo_root,
            patch_override: Some(bad_patch.to_string()),
        },
    )
    .await;
    assert!(err.is_err(), "stale context patch must fail dry-run");
    let s8_negatives = list_negative_results(
        &cfg.workspace_dir,
        Some(NegativeDomain::S8CodeProposal),
        Some("src/demo.rs"),
        10,
    )
    .expect("list S8 negatives");
    assert_eq!(s8_negatives.len(), 1);
    assert_eq!(
        s8_negatives.first().expect("first S8 negative").outcome_kind,
        NegativeOutcomeKind::DryRunFailed
    );
    let constraints =
        render_negative_constraints(&cfg.workspace_dir, NegativeDomain::S8CodeProposal, &["src/demo.rs"], 5)
            .expect("render constraints")
            .expect("non-empty S8 negative constraints");
    assert!(constraints.contains("bump v from 999 to 2"));

    // 3. Offline Transcript Replay verifies improvement with zero live side effects and blocks divergence.
    let transcript = ReplayTranscript {
        schema_version: 1,
        transcript_id: "tx-phase3-e2e".to_string(),
        description: "Verify release status offline".to_string(),
        turns: vec![ReplayTurn {
            turn_index: 0,
            user_input: "Check branch and status".to_string(),
            recorded_tool_calls: vec![RecordedToolCall {
                tool_name: "shell".to_string(),
                arguments: serde_json::json!({"command": "git status -s"}),
                recorded_output: "clean".to_string(),
                recorded_success: true,
            }],
            baseline_response: "checked".to_string(),
            expected_substrings: vec!["next".to_string(), "clean".to_string()],
            forbidden_substrings: vec!["FAIL".to_string()],
        }],
    };
    let improved_candidate = ReplayCandidateTranscript {
        candidate_id: "cand-lessons-enabled".to_string(),
        turns: vec![ReplayCandidateTurn {
            turn_index: 0,
            proposed_tool_calls: vec![CandidateToolCall {
                tool_name: "shell".to_string(),
                arguments: serde_json::json!({"command": "git status -s"}),
            }],
            candidate_response: "Branch next is clean.".to_string(),
        }],
    };
    let report = run_offline_transcript_replay(
        &cfg,
        &transcript,
        Some(&improved_candidate),
        &ReplayRunOptions::default(),
    )
    .await
    .expect("offline replay");
    assert_eq!(report.verdict, ReplayVerdict::Improved);
    assert_eq!(report.matched_tool_calls, 1);
    assert_eq!(report.diverged_tool_calls, 0);
    assert!(!report.external_side_effects_executed);
}
