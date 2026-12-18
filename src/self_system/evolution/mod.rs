//! Evolution subsystem record/storage/config/trace primitives.

pub mod analyzer;
pub mod auto_distill;
pub mod autopilot;
pub mod calibration;
pub mod code_proposals;
pub mod commit;
pub mod config;
pub mod cycle_types;
pub mod engine;
pub mod gate;
pub mod j2_export;
pub mod judge;
pub mod ledger_source;
pub mod lessons;
pub mod memory_safety;
pub mod negative_ledger;
pub mod pipeline;
pub mod prompt_evolution;
pub mod proposal;
pub mod record;
pub mod replay;
pub mod rollback;
pub mod s8_sandbox_loop;
pub mod safety_utils;
pub mod scheduler;
pub mod storage;
pub mod trace;
pub mod tv_contracts;
pub mod tv_handoff;

pub use analyzer::{AnalyzerDataSource, CandidatePriority, EvolutionAnalyzer, EvolutionCandidate, TrendAnalysis};
pub use auto_distill::{
    BenchmarkCase, BenchmarkGateReport, BenchmarkSuiteManifest, DistillOutcomeReport, DistillOutcomeRequest,
    benchmarks_dir, distill_turn_outcome, load_baseline_results, load_benchmark_suite, run_benchmark_gate,
};
pub use autopilot::{
    AutopilotTickReport, AutopilotTickRequest, autopilot_history_path, autopilot_last_path, run_autopilot_tick,
};
pub use calibration::{L1CalibrationOutcome, collect_causal_telemetry_samples, run_l1_causal_calibration};
pub use code_proposals::{
    CodeProposalRecord, CodeProposalRequest, CodeProposalStatus, CodeProposalVerification, create_code_proposal,
    list_code_proposals, read_code_proposal,
};
pub use config::{
    EvolutionConfig, EvolutionMode, EvolutionRetentionConfig, EvolutionRuntimeConfig, SharedEvolutionConfig,
    new_shared_evolution_config,
};
pub use cycle_types::{
    ChangeOperation, ChangeTarget, CycleOutcome, EvolutionCycle, EvolutionProposal, EvolutionSignals,
    EvolutionValidation, FitnessTrend, RiskLevel, ValidationStatus,
};
pub use engine::{CycleResult, EngineCycleInput, EvolutionEngine, FileChange, PendingChange, run_engine_cycle};
pub use j2_export::{
    J2DiagnosticSample, J2ExportIssue, J2ExportOptions, J2ExportReport, J2TrajectoryCandidate,
    PRX_TRAJECTORY_SCHEMA_V1, PrxTrajectoryManifest, PrxTrajectoryMessage, PrxTrajectorySample, PrxTrajectoryToolCall,
    export_j2_trajectories, validate_j2_messages, verify_j2_export_bundle,
};
pub use ledger_source::LedgerAnalyzerDataSource;
pub use lessons::{
    EvolveLesson, LessonRecoveryDetails, LessonSource, RecordLessonInput, canonicalize_evolution_domain,
    expand_domain_aliases, extract_injected_lesson_ids, lessons_store_path, list_lessons,
    map_evolution_domain_to_negative, record_attributed_lesson_outcome, record_lesson, record_lesson_outcome,
    record_lesson_with_details, render_lesson_context,
};
pub use memory_safety::{MemorySafetyFilter, SafetyIssueKind, SourceMetadata};
pub use negative_ledger::{
    NegativeDomain, NegativeOutcomeKind, NegativeResultEntry, RecordNegativeResultInput, list_negative_results,
    negative_ledger_path, record_negative_result, render_negative_constraints,
};
pub use pipeline::{CommitDecision, EvolutionPipeline, EvolutionTrigger, JudgeOutcome, PipelineRunReport};
pub use prompt_evolution::PromptEvolutionEngine;
pub use proposal::{
    EvolutionProposalDraft, EvolutionTargetResource, JudgeVerdict, ProposalFilter, ProposalStatusUpdate,
    ProposedChange, RollbackAnchor,
};
pub use record::{
    Actor, ChangeType, DataBasis, DecisionLog, DecisionType, EvolutionLayer, EvolutionLog, EvolutionResult,
    MemoryAccessLog, MemoryAction, Outcome, TaskType,
};
pub use replay::{
    CandidateToolCall, RecordedToolCall, ReplayCandidateTranscript, ReplayCandidateTurn, ReplayReport,
    ReplayRunOptions, ReplayToolComparison, ReplayToolStatus, ReplayTranscript, ReplayTurn, ReplayTurnComparison,
    ReplayVerdict, list_replay_reports, load_candidate_transcript, load_replay_transcript, replays_root_dir,
    run_offline_transcript_replay,
};
pub use rollback::{CircuitBreaker, CircuitBreakerState, RollbackManager};
pub use s8_sandbox_loop::{
    S8RoundOutcome, S8SandboxLoopReport, S8SandboxLoopRequest, run_s8_sandbox_loop, s8_runs_dir,
};
pub use scheduler::EvolutionScheduler;
pub use storage::{AsyncJsonlWriter, JsonlRetentionPolicy, JsonlStoragePaths};
pub use trace::{TraceContext, current_trace, with_trace};
pub use tv_contracts::{
    GrpoGroupFilterReport, RULE_VERSION_REWARD_TRUTH_V2_1, S8EvidenceContext, SCHEMA_EVIDENCE_V1, SCHEMA_PAIR_V1,
    SCHEMA_REWARD_V1, SCHEMA_ROLLOUT_V1, SCHEMA_RUN_V1, SCHEMA_SNAPSHOT_V1, SCHEMA_SPLIT_REGISTRY_V1,
    SCHEMA_STEP_LABEL_V1, SCHEMA_STEP_RECEIPT_V1, TvEvidenceAttestation, TvEvidenceExit, TvEvidenceMetrics,
    TvEvidenceOutcome, TvEvidenceV1, TvResourceEvent, TvRewardV1, TvSplitKind, TvSplitRegistryEntryV1,
    build_tv_evidence_from_s8, evaluate_reward_truth_v2_1, filter_grpo_eligible_groups, is_attributed_oom_event,
    normalized_task_digest, parse_strict_jsonl_file, parse_tv_evidence_v1_strict, validate_split_registry_entries,
    validate_tv_evidence_v1, verify_no_duplicate_json_keys, verify_split_registry_coverage,
    write_canonical_jsonl_atomic,
};

#[cfg(test)]
mod rsi_e2e_tests;
