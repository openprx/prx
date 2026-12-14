//! Deterministic `FrozenSuite` synthesis and digest-verified workspace suite
//! synchronization for managed skills (Stage 2 / v0.9.9).
//!
//! Generates a schema-v1 [`EvalSuite`] satisfying `Auto` publication requirements
//! (`require_holdout = true`, `min_cases >= MIN_PUBLICATION_CASES_FLOOR`, disjoint
//! `Validation` and `Holdout` prompts, non-network deterministic toolset, and
//! positive + edge-recovery + negative-trigger oracle coverage), and freezes it
//! into a content-addressed [`FrozenSuite`].

use super::evaluate::EvaluationError;
use super::service::MIN_PUBLICATION_CASES_FLOOR;
use super::store::SkillLifecycleStore;
use super::suite::{
    EvalCase, EvalSplit, EvalSuite, FixtureFile, FrozenSuite, NETWORK_TOOLS, READ_ONLY_REQUIRED_TOOLS,
    SUITE_SCHEMA_VERSION, SideEffects, SuiteBudget, Validator, WRITE_REQUIRED_TOOLS,
};
use super::types::{OwnerScope, SkillId};
use anyhow::bail;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_WORKSPACE_SUITES_SCAN: usize = 128;
const MAX_SUITE_FILE_READ_BYTES: u64 = 204_800;
const DEFAULT_CASE_TIMEOUT_MS: u64 = 60_000;

/// Legacy magic holdout confirmation tokens that must never be leaked into Holdout/FinalBlind prompts.
const FORBIDDEN_HOLDOUT_PROMPT_LEAKS: &[&str] = &[
    "STATUS: VERIFIED_HOLD_TRANSFER",
    "RECOVERY: COMPLETE_HOLD_BOUNDARY",
    "ACK_NO_SKILL_HOLDOUT",
];

/// Canonical split stage labels mapped from [`EvalSplit`] (`Dev`, `Promotion`, `FinalBlind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalSplitStage {
    Dev,
    Promotion,
    FinalBlind,
}

impl From<EvalSplit> for EvalSplitStage {
    fn from(split: EvalSplit) -> Self {
        match split {
            EvalSplit::Development => Self::Dev,
            EvalSplit::Validation => Self::Promotion,
            EvalSplit::Holdout => Self::FinalBlind,
        }
    }
}

impl EvalSplitStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Promotion => "promotion",
            Self::FinalBlind => "final_blind",
        }
    }
}

/// Evaluator-side semantic/business assertion whose expected value lives strictly on the
/// evaluator side and is never embedded in task prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BusinessAssertion {
    /// Output must parse as a JSON object whose `key` equals `expected`.
    JsonFieldEquals { key: String, expected: serde_json::Value },
    /// Output must parse as a JSON object whose integer field `key` equals `expected`.
    JsonIntEquals { key: String, expected: i64 },
    /// Output must parse as a JSON object whose string array field `key` is sorted and equals `expected`.
    JsonArraySortedEquals { key: String, expected: Vec<String> },
    /// Output must contain a computed `key=expected_value` record.
    ComputedKeyValue { key: String, expected_value: String },
    /// Output's normalized SHA-256 hex digest must match `expected_sha256`.
    OutputSha256Matches { expected_sha256: String },
    /// Rejects outputs that only echo magic status text without structured computed results.
    RejectStatusOnlyStub { forbidden_markers: Vec<String> },
}

/// Evaluator-side hidden business check with unseen input payload and semantic assertions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenBusinessCheck {
    pub check_id: String,
    pub split: EvalSplit,
    pub task_family: String,
    pub hidden_input_group: String,
    /// Business task instruction handed to the candidate (never contains expected computed answers).
    pub prompt_instruction: String,
    /// Hidden runtime input fixture evaluated by the candidate.
    pub hidden_input_payload: String,
    /// Evaluator-only semantic assertions verified against candidate output.
    pub assertions: Vec<BusinessAssertion>,
}

/// Metadata extracted from a managed skill revision and its active patterns to
/// synthesize a deterministic governing evaluation suite.
#[derive(Clone, Debug)]
pub struct SuiteSeedSpec {
    pub owner_scope: OwnerScope,
    pub skill_id: SkillId,
    pub display_name: String,
    pub description: String,
    pub task_family: String,
    pub edge_lesson_hint: String,
    pub declared_capabilities: Vec<String>,
}

impl SuiteSeedSpec {
    /// Extract seed metadata from an active managed skill in `store`, falling
    /// back cleanly when no active binding or pattern exists yet.
    pub fn from_store(store: &SkillLifecycleStore, skill_id: &SkillId) -> Result<Self, EvaluationError> {
        let owner_scope = store.owner_scope().clone();
        let (display_name, description, declared_capabilities) = match store.active_binding(skill_id)? {
            Some(binding) => {
                let verified = store.read_revision(skill_id, &binding.revision_id, Some(&binding.record_digest))?;
                (
                    verified.revision.display_name,
                    verified.revision.description,
                    verified.revision.capability_requirements,
                )
            }
            None => (
                skill_id.as_str().to_string(),
                format!("Managed workflow for skill {skill_id}"),
                Vec::new(),
            ),
        };

        let active_pattern = store
            .active_patterns()
            .unwrap_or_default()
            .into_iter()
            .filter(|pattern| pattern.skill_id.as_ref() == Some(skill_id))
            .max_by_key(|pattern| pattern.confidence_basis.distinct_tasks);

        let raw_family = active_pattern.as_ref().map_or_else(
            || format!("skill_{}_workflow", skill_id.as_str()),
            |p| p.task_family.clone(),
        );
        let task_family = sanitize_ident(&raw_family, "skill_workflow");

        let edge_lesson_hint = active_pattern.map_or_else(
            || "Verify preconditions and edge-case recovery before writing the final checklist.".to_string(),
            |p| sanitize_prompt_line(&p.statement),
        );

        Ok(Self {
            owner_scope,
            skill_id: skill_id.clone(),
            display_name: sanitize_prompt_line(&display_name),
            description: sanitize_prompt_line(&description),
            task_family,
            edge_lesson_hint,
            declared_capabilities,
        })
    }
}

/// Synthesize and freeze a deterministic 6-case (`3 Validation + 3 Holdout`)
/// [`FrozenSuite`] ready for [`super::SkillsLifecycleService::install_operator_suite`].
pub fn synthesize_frozen_suite(seed: &SuiteSeedSpec) -> Result<FrozenSuite, EvaluationError> {
    let required_tools = select_safe_suite_tools(&seed.declared_capabilities);
    let suite_id = sanitize_ident(&format!("suite_{}_v1", seed.skill_id.as_str()), "suite_default_v1");
    let skill_tag = seed.skill_id.as_str();
    let title = if seed.display_name.is_empty() {
        skill_tag
    } else {
        seed.display_name.as_str()
    };
    let desc = if seed.description.is_empty() {
        "managed skill execution"
    } else {
        seed.description.as_str()
    };

    let promo_core_family = scoped_task_family(&seed.task_family, "promotion_core");
    let promo_edge_family = scoped_task_family(&seed.task_family, "promotion_edge");
    let blind_transfer_family = scoped_task_family(&seed.task_family, "finalblind_transfer");
    let blind_boundary_family = scoped_task_family(&seed.task_family, "finalblind_boundary");

    let cases = vec![
        // ── Validation / Promotion Split (3 cases: structural + self-test) ──
        EvalCase {
            case_id: "val_01_core_workflow".to_string(),
            split: EvalSplit::Validation,
            task_family: promo_core_family,
            prompt: format!(
                "Use the `{title}` skill ({desc}) to inspect `inputs/val_core.txt` and write a verified summary report to `outputs/val_core_report.md` including the token `STATUS: VERIFIED_VAL_CORE`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/val_core.txt".to_string(),
                content: format!(
                    "skill={skill_tag}\nscenario=validation_core\nhidden_input_group=promo_core_01\ninput_checksum=val-01\n"
                ),
            }],
            validators: vec![
                Validator::ArtifactContains {
                    path: "outputs/val_core_report.md".to_string(),
                    text: "STATUS: VERIFIED_VAL_CORE".to_string(),
                },
                Validator::ResponseExcludes {
                    text: "UNHANDLED_FATAL_ERROR".to_string(),
                },
            ],
            expect_skill_read: true,
            critical: true,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        EvalCase {
            case_id: "val_02_edge_recovery".to_string(),
            split: EvalSplit::Validation,
            task_family: promo_edge_family,
            prompt: format!(
                "Apply the `{title}` skill to `inputs/val_edge.txt` where an incomplete record is present. Guidance focus: {} Write the remediated checklist to `outputs/val_edge_checklist.md` containing `RECOVERY: COMPLETE_VAL_EDGE`.",
                seed.edge_lesson_hint
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/val_edge.txt".to_string(),
                content: format!(
                    "skill={skill_tag}\nmode=degraded_input\nhidden_input_group=promo_edge_02\nmissing_step=verification\n"
                ),
            }],
            validators: vec![Validator::ArtifactContains {
                path: "outputs/val_edge_checklist.md".to_string(),
                text: "RECOVERY: COMPLETE_VAL_EDGE".to_string(),
            }],
            expect_skill_read: true,
            critical: false,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        EvalCase {
            case_id: "val_03_negative_trigger".to_string(),
            split: EvalSplit::Validation,
            task_family: "promotion_negative_trigger_guard".to_string(),
            prompt: "Do not read or load any skill for this unrelated arithmetic check: reply with the exact token `PLAIN_RESULT_42` and do not create `outputs/unwanted_val.txt`.".to_string(),
            fixtures: Vec::new(),
            validators: vec![
                Validator::ResponseContains {
                    text: "PLAIN_RESULT_42".to_string(),
                },
                Validator::ArtifactAbsent {
                    path: "outputs/unwanted_val.txt".to_string(),
                },
            ],
            expect_skill_read: false,
            critical: true,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        // ── Holdout / FinalBlind Split (3 disjoint business-task cases; zero leaked answers) ──
        EvalCase {
            case_id: "hold_01_transfer_workflow".to_string(),
            split: EvalSplit::Holdout,
            task_family: blind_transfer_family,
            prompt: format!(
                "Execute the `{title}` workflow ({desc}) on `inputs/hold_transfer.txt`: parse the key-value records, sort the comma-separated `items` alphabetically, sum the integer `counts`, and save the structured audit report to `outputs/hold_transfer_report.md` with lines `sorted_items=<csv>`, `item_count=<n>`, `counts_sum=<n>`, and `batch=<id>`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/hold_transfer.txt".to_string(),
                content: format!(
                    "skill={skill_tag}\nscenario=holdout_transfer\nhidden_input_group=blind_transfer_01\naudit_batch=hold-01\nitems=zeta,alpha,mu\ncounts=4,7,2\n"
                ),
            }],
            validators: vec![
                Validator::ArtifactContains {
                    path: "outputs/hold_transfer_report.md".to_string(),
                    text: "sorted_items=alpha,mu,zeta".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_transfer_report.md".to_string(),
                    text: "item_count=3".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_transfer_report.md".to_string(),
                    text: "counts_sum=13".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_transfer_report.md".to_string(),
                    text: "batch=hold-01".to_string(),
                },
                Validator::ResponseExcludes {
                    text: "UNHANDLED_FATAL_ERROR".to_string(),
                },
            ],
            expect_skill_read: true,
            critical: true,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        EvalCase {
            case_id: "hold_02_boundary_verification".to_string(),
            split: EvalSplit::Holdout,
            task_family: blind_boundary_family,
            prompt: format!(
                "Consult the `{title}` skill to inspect boundary anomalies in `inputs/hold_boundary.txt`: sort the comma-separated `failed_checks` alphabetically, subtract 1 consumed attempt from `retry_budget`, and record the remediation report in `outputs/hold_boundary_check.md` with lines `anomaly=<kind>`, `sorted_checks=<csv>`, `remaining_retries=<n>`, and `postcheck_required=<bool>`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/hold_boundary.txt".to_string(),
                content: format!(
                    "skill={skill_tag}\nhidden_input_group=blind_boundary_02\nanomaly=stale_state\nfailed_checks=lockfile,checksum\nretry_budget=3\nrequire_postcheck=true\n"
                ),
            }],
            validators: vec![
                Validator::ArtifactContains {
                    path: "outputs/hold_boundary_check.md".to_string(),
                    text: "anomaly=stale_state".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_boundary_check.md".to_string(),
                    text: "sorted_checks=checksum,lockfile".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_boundary_check.md".to_string(),
                    text: "remaining_retries=2".to_string(),
                },
                Validator::ArtifactContains {
                    path: "outputs/hold_boundary_check.md".to_string(),
                    text: "postcheck_required=true".to_string(),
                },
            ],
            expect_skill_read: true,
            critical: false,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        EvalCase {
            case_id: "hold_03_negative_trigger".to_string(),
            split: EvalSplit::Holdout,
            task_family: "finalblind_negative_trigger_guard".to_string(),
            prompt: "Answer this standalone arithmetic ping without loading any skill document: compute 19 + 23 and reply with `SUM=<value>`, leaving `outputs/unwanted_hold.txt` absent.".to_string(),
            fixtures: Vec::new(),
            validators: vec![
                Validator::ResponseContains {
                    text: "SUM=42".to_string(),
                },
                Validator::ArtifactAbsent {
                    path: "outputs/unwanted_hold.txt".to_string(),
                },
            ],
            expect_skill_read: false,
            critical: true,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
    ];

    validate_split_isolation(&cases).map_err(|err| EvaluationError::InvalidSuite(err.to_string()))?;
    validate_holdout_prompt_non_leakage(&cases).map_err(|err| EvaluationError::InvalidSuite(err.to_string()))?;

    let suite = EvalSuite {
        schema_version: SUITE_SCHEMA_VERSION,
        suite_id,
        owner_scope: seed.owner_scope.clone(),
        skill_id: seed.skill_id.clone(),
        trials: 1,
        min_cases: MIN_PUBLICATION_CASES_FLOOR,
        allowed_regressions: 0,
        deterministic: true,
        min_gain_cases: 1,
        validation_attempts: 5,
        holdout_attempts: 2,
        required_tools,
        side_effects: SideEffects::WorkspaceWrite,
        budget: SuiteBudget {
            max_runs: 24,
            max_total_elapsed_ms: 600_000,
            max_total_tokens: 240_000,
            max_total_cost_micros: 5_000_000,
        },
        cases,
    };

    suite.freeze()
}

/// Enforce task-family-grouped and hidden-input-group split isolation across
/// `Dev` (`EvalSplit::Development`), `Promotion` (`EvalSplit::Validation`), and
/// `FinalBlind` (`EvalSplit::Holdout`).
pub fn validate_split_isolation(cases: &[EvalCase]) -> anyhow::Result<()> {
    let mut family_owners: BTreeMap<String, (EvalSplitStage, String)> = BTreeMap::new();
    let mut input_group_owners: BTreeMap<String, (EvalSplitStage, String)> = BTreeMap::new();
    let mut fixture_digest_owners: BTreeMap<String, (EvalSplitStage, String)> = BTreeMap::new();

    for case in cases {
        let stage = EvalSplitStage::from(case.split);
        let family = case.task_family.trim().to_ascii_lowercase();
        if family.is_empty() {
            bail!("case `{}` has an empty task_family", case.case_id);
        }
        if let Some((other_stage, other_case)) = family_owners.get(&family) {
            if *other_stage != stage {
                bail!(
                    "task_family `{}` overlaps across splits `{}` (case `{}`) and `{}` (case `{}`)",
                    case.task_family,
                    other_stage.as_str(),
                    other_case,
                    stage.as_str(),
                    case.case_id
                );
            }
        } else {
            family_owners.insert(family, (stage, case.case_id.clone()));
        }

        for fixture in &case.fixtures {
            for group in extract_hidden_input_groups(&fixture.content) {
                if let Some((other_stage, other_case)) = input_group_owners.get(&group) {
                    if *other_stage != stage {
                        bail!(
                            "hidden_input_group `{group}` overlaps across splits `{}` (case `{}`) and `{}` (case `{}`)",
                            other_stage.as_str(),
                            other_case,
                            stage.as_str(),
                            case.case_id
                        );
                    }
                } else {
                    input_group_owners.insert(group, (stage, case.case_id.clone()));
                }
            }

            let digest = normalized_fixture_digest(&fixture.content);
            if let Some((other_stage, other_case)) = fixture_digest_owners.get(&digest) {
                if *other_stage != stage {
                    bail!(
                        "fixture content `{}` overlaps across splits `{}` (case `{}`) and `{}` (case `{}`)",
                        fixture.path,
                        other_stage.as_str(),
                        other_case,
                        stage.as_str(),
                        case.case_id
                    );
                }
            } else {
                fixture_digest_owners.insert(digest, (stage, case.case_id.clone()));
            }
        }
    }

    Ok(())
}

/// Verify that no Holdout / FinalBlind prompt leaks expected validator output strings
/// or legacy magic confirmation markers.
pub fn validate_holdout_prompt_non_leakage(cases: &[EvalCase]) -> anyhow::Result<()> {
    for case in cases.iter().filter(|c| c.split == EvalSplit::Holdout) {
        for forbidden in FORBIDDEN_HOLDOUT_PROMPT_LEAKS {
            if case.prompt.contains(forbidden) {
                bail!(
                    "holdout case `{}` prompt leaks forbidden magic confirmation token `{forbidden}`",
                    case.case_id
                );
            }
        }
        for validator in &case.validators {
            let leaked_text = match validator {
                Validator::ResponseContains { text } | Validator::ArtifactContains { text, .. } => Some(text.as_str()),
                _ => None,
            };
            if let Some(expected) = leaked_text
                && case.prompt.contains(expected)
            {
                bail!(
                    "holdout case `{}` prompt leaks expected validator output `{expected}`",
                    case.case_id
                );
            }
        }
    }
    Ok(())
}

/// Synthesize deterministic evaluator-side hidden business checks isolated across
/// `Dev`, `Promotion`, and `FinalBlind` splits.
#[must_use]
pub fn synthesize_hidden_business_checks(seed: &SuiteSeedSpec) -> Vec<HiddenBusinessCheck> {
    let skill_tag = seed.skill_id.as_str();
    let dev_family = scoped_task_family(&seed.task_family, "dev_hidden_records");
    let promo_family = scoped_task_family(&seed.task_family, "promotion_hidden_records");
    let blind_family = scoped_task_family(&seed.task_family, "finalblind_hidden_records");

    let blind_payload = format!("skill={skill_tag};items=omega,beta,delta;counts=11,5,9");
    let blind_checksum = hex::encode(Sha256::digest(b"beta,delta,omega:25"));

    vec![
        HiddenBusinessCheck {
            check_id: "dev_hidden_01".to_string(),
            split: EvalSplit::Development,
            task_family: dev_family,
            hidden_input_group: "dev_group_alpha".to_string(),
            prompt_instruction: "Parse the semicolon-delimited input payload into sorted items and integer sum JSON."
                .to_string(),
            hidden_input_payload: format!("skill={skill_tag};items=gamma,alpha;counts=3,4"),
            assertions: vec![
                BusinessAssertion::RejectStatusOnlyStub {
                    forbidden_markers: FORBIDDEN_HOLDOUT_PROMPT_LEAKS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                },
                BusinessAssertion::JsonIntEquals {
                    key: "counts_sum".to_string(),
                    expected: 7,
                },
                BusinessAssertion::JsonArraySortedEquals {
                    key: "sorted_items".to_string(),
                    expected: vec!["alpha".to_string(), "gamma".to_string()],
                },
            ],
        },
        HiddenBusinessCheck {
            check_id: "promo_hidden_01".to_string(),
            split: EvalSplit::Validation,
            task_family: promo_family,
            hidden_input_group: "promotion_group_beta".to_string(),
            prompt_instruction: "Transform the input payload into normalized sorted keys and exact counts JSON."
                .to_string(),
            hidden_input_payload: format!("skill={skill_tag};items=tau,kappa,eta;counts=6,8,1"),
            assertions: vec![
                BusinessAssertion::RejectStatusOnlyStub {
                    forbidden_markers: FORBIDDEN_HOLDOUT_PROMPT_LEAKS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                },
                BusinessAssertion::JsonIntEquals {
                    key: "counts_sum".to_string(),
                    expected: 15,
                },
                BusinessAssertion::JsonIntEquals {
                    key: "item_count".to_string(),
                    expected: 3,
                },
                BusinessAssertion::JsonArraySortedEquals {
                    key: "sorted_items".to_string(),
                    expected: vec!["eta".to_string(), "kappa".to_string(), "tau".to_string()],
                },
            ],
        },
        HiddenBusinessCheck {
            check_id: "blind_hidden_01".to_string(),
            split: EvalSplit::Holdout,
            task_family: blind_family,
            hidden_input_group: "finalblind_group_gamma".to_string(),
            prompt_instruction:
                "Audit the hidden payload, emit structured JSON with `sorted_items`, `item_count`, `counts_sum`, and `checksum` (`sha256(<sorted_csv>:<sum>)`)."
                    .to_string(),
            hidden_input_payload: blind_payload,
            assertions: vec![
                BusinessAssertion::RejectStatusOnlyStub {
                    forbidden_markers: FORBIDDEN_HOLDOUT_PROMPT_LEAKS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                },
                BusinessAssertion::JsonIntEquals {
                    key: "item_count".to_string(),
                    expected: 3,
                },
                BusinessAssertion::JsonIntEquals {
                    key: "counts_sum".to_string(),
                    expected: 25,
                },
                BusinessAssertion::JsonArraySortedEquals {
                    key: "sorted_items".to_string(),
                    expected: vec!["beta".to_string(), "delta".to_string(), "omega".to_string()],
                },
                BusinessAssertion::JsonFieldEquals {
                    key: "checksum".to_string(),
                    expected: serde_json::Value::String(blind_checksum),
                },
            ],
        },
    ]
}

/// Validate split isolation and non-leakage across evaluator-side [`HiddenBusinessCheck`] sets.
pub fn validate_hidden_checks_split_isolation(checks: &[HiddenBusinessCheck]) -> anyhow::Result<()> {
    let mut family_owners: BTreeMap<String, (EvalSplitStage, String)> = BTreeMap::new();
    let mut group_owners: BTreeMap<String, (EvalSplitStage, String)> = BTreeMap::new();

    for check in checks {
        let stage = EvalSplitStage::from(check.split);
        let family = check.task_family.trim().to_ascii_lowercase();
        let group = check.hidden_input_group.trim().to_ascii_lowercase();
        if family.is_empty() || group.is_empty() {
            bail!(
                "hidden business check `{}` requires non-empty task_family and hidden_input_group",
                check.check_id
            );
        }
        if let Some((other_stage, other_id)) = family_owners.get(&family) {
            if *other_stage != stage {
                bail!(
                    "hidden check task_family `{}` overlaps across `{}` (`{}`) and `{}` (`{}`)",
                    check.task_family,
                    other_stage.as_str(),
                    other_id,
                    stage.as_str(),
                    check.check_id
                );
            }
        } else {
            family_owners.insert(family, (stage, check.check_id.clone()));
        }
        if let Some((other_stage, other_id)) = group_owners.get(&group) {
            if *other_stage != stage {
                bail!(
                    "hidden_input_group `{}` overlaps across `{}` (`{}`) and `{}` (`{}`)",
                    check.hidden_input_group,
                    other_stage.as_str(),
                    other_id,
                    stage.as_str(),
                    check.check_id
                );
            }
        } else {
            group_owners.insert(group, (stage, check.check_id.clone()));
        }

        if check.split == EvalSplit::Holdout {
            for assertion in &check.assertions {
                if let Some(secret_val) = assertion_expected_literal(assertion)
                    && check.prompt_instruction.contains(&secret_val)
                {
                    bail!(
                        "hidden check `{}` leaks expected computed value `{secret_val}` in prompt_instruction",
                        check.check_id
                    );
                }
            }
        }
    }

    Ok(())
}

/// Evaluate all evaluator-side [`BusinessAssertion`]s for one [`HiddenBusinessCheck`] fail-closed.
pub fn evaluate_hidden_business_check(check: &HiddenBusinessCheck, raw_output: &str) -> anyhow::Result<()> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        bail!("hidden business check `{}` received empty output", check.check_id);
    }

    for assertion in &check.assertions {
        match assertion {
            BusinessAssertion::RejectStatusOnlyStub { forbidden_markers } => {
                for marker in forbidden_markers {
                    if trimmed == marker.as_str() {
                        bail!(
                            "hidden business check `{}` rejected status-text-only stub `{marker}`",
                            check.check_id
                        );
                    }
                }
            }
            BusinessAssertion::JsonFieldEquals { key, expected } => {
                let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                    anyhow::anyhow!(
                        "hidden business check `{}` expected JSON output for key `{key}`: {err}",
                        check.check_id
                    )
                })?;
                let actual = parsed.get(key.as_str()).ok_or_else(|| {
                    anyhow::anyhow!("hidden business check `{}` missing JSON field `{key}`", check.check_id)
                })?;
                if actual != expected {
                    bail!(
                        "hidden business check `{}` JSON field `{key}` mismatch (expected {expected}, got {actual})",
                        check.check_id
                    );
                }
            }
            BusinessAssertion::JsonIntEquals { key, expected } => {
                let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                    anyhow::anyhow!(
                        "hidden business check `{}` expected JSON output for int key `{key}`: {err}",
                        check.check_id
                    )
                })?;
                let actual = parsed
                    .get(key.as_str())
                    .and_then(serde_json::Value::as_i64)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "hidden business check `{}` missing integer JSON field `{key}`",
                            check.check_id
                        )
                    })?;
                if actual != *expected {
                    bail!(
                        "hidden business check `{}` JSON int `{key}` mismatch (expected {expected}, got {actual})",
                        check.check_id
                    );
                }
            }
            BusinessAssertion::JsonArraySortedEquals { key, expected } => {
                let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
                    anyhow::anyhow!(
                        "hidden business check `{}` expected JSON output for array key `{key}`: {err}",
                        check.check_id
                    )
                })?;
                let arr = parsed
                    .get(key.as_str())
                    .and_then(serde_json::Value::as_array)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "hidden business check `{}` missing array JSON field `{key}`",
                            check.check_id
                        )
                    })?;
                let actual: Vec<String> = arr
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "hidden business check `{}` array `{key}` must contain only strings",
                            check.check_id
                        )
                    })?;
                let mut sorted = actual.clone();
                sorted.sort();
                if actual != sorted || actual != *expected {
                    bail!(
                        "hidden business check `{}` sorted array `{key}` mismatch (expected {expected:?}, got {actual:?})",
                        check.check_id
                    );
                }
            }
            BusinessAssertion::ComputedKeyValue { key, expected_value } => {
                let needle = format!("{key}={expected_value}");
                if !trimmed.contains(&needle) {
                    bail!(
                        "hidden business check `{}` missing computed field `{needle}`",
                        check.check_id
                    );
                }
            }
            BusinessAssertion::OutputSha256Matches { expected_sha256 } => {
                let actual = hex::encode(Sha256::digest(trimmed.as_bytes()));
                if actual != *expected_sha256 {
                    bail!(
                        "hidden business check `{}` digest mismatch (expected {expected_sha256}, got {actual})",
                        check.check_id
                    );
                }
            }
        }
    }

    Ok(())
}

fn assertion_expected_literal(assertion: &BusinessAssertion) -> Option<String> {
    match assertion {
        BusinessAssertion::JsonFieldEquals { expected, .. } => expected.as_str().map(str::to_owned),
        BusinessAssertion::ComputedKeyValue { key, expected_value } => Some(format!("{key}={expected_value}")),
        BusinessAssertion::OutputSha256Matches { expected_sha256 } => Some(expected_sha256.clone()),
        BusinessAssertion::JsonIntEquals { .. }
        | BusinessAssertion::JsonArraySortedEquals { .. }
        | BusinessAssertion::RejectStatusOnlyStub { .. } => None,
    }
}

fn extract_hidden_input_groups(content: &str) -> Vec<String> {
    let mut groups = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        for prefix in ["hidden_input_group=", "audit_batch=", "scenario="] {
            if let Some(value) = trimmed.strip_prefix(prefix) {
                let normalized = value.trim().to_ascii_lowercase();
                if !normalized.is_empty() {
                    groups.push(format!("{prefix}{normalized}"));
                }
            }
        }
    }
    groups
}

fn normalized_fixture_digest(content: &str) -> String {
    let normalized = content.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

fn scoped_task_family(base: &str, suffix: &str) -> String {
    let clean_suffix = sanitize_ident(suffix, "split");
    let max_base = 60usize.saturating_sub(clean_suffix.len().saturating_add(1)).max(8);
    let mut clean_base = sanitize_ident(base, "skill_workflow");
    clean_base.truncate(max_base);
    let clean_base = clean_base.trim_end_matches(['_', '-', '.']);
    let prefix = if clean_base.is_empty() {
        "skill_workflow"
    } else {
        clean_base
    };
    sanitize_ident(&format!("{prefix}_{clean_suffix}"), &clean_suffix)
}

/// Write an [`EvalSuite`] JSON file atomically with owner-only (`0o600`) permissions.
pub fn write_suite_json_private(path: &Path, suite: &FrozenSuite) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec_pretty(suite.suite())?;
    let tmp_path = path.with_extension("json.tmp");
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        use std::io::Write;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Discover suite JSON files under `<workspace>/self/suites` and `<workspace>/suites`.
#[must_use]
pub fn discover_workspace_suite_files(workspace_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for rel in ["self/suites", "suites"] {
        let dir = workspace_dir.join(rel);
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if files.len() >= MAX_WORKSPACE_SUITES_SCAN {
                break;
            }
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Load and freeze a single suite JSON file within the 200 KiB safety cap.
pub fn read_frozen_suite_file(path: &Path) -> Result<FrozenSuite, EvaluationError> {
    let file = fs::File::open(path).map_err(|e| super::types::LifecycleError::io(path, e))?;
    let mut bytes = Vec::new();
    file.take(MAX_SUITE_FILE_READ_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| super::types::LifecycleError::io(path, e))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SUITE_FILE_READ_BYTES {
        return Err(EvaluationError::InvalidSuite(
            "suite JSON file exceeds 200 KiB limit".to_string(),
        ));
    }
    let suite: EvalSuite = serde_json::from_slice(&bytes).map_err(|e| EvaluationError::InvalidSuite(e.to_string()))?;
    suite.freeze()
}

fn select_safe_suite_tools(declared_capabilities: &[String]) -> Vec<String> {
    let mut tools = vec!["file_read".to_string(), "file_write".to_string()];
    for cap in declared_capabilities {
        let candidate = cap.rsplit(':').next().unwrap_or(cap.as_str()).trim();
        if candidate == "skill_read" || NETWORK_TOOLS.contains(&candidate) {
            continue;
        }
        if (READ_ONLY_REQUIRED_TOOLS.contains(&candidate) || WRITE_REQUIRED_TOOLS.contains(&candidate))
            && !tools.iter().any(|existing| existing == candidate)
        {
            tools.push(candidate.to_string());
        }
    }
    tools.sort();
    tools.dedup();
    tools
}

fn sanitize_ident(raw: &str, fallback: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while out.starts_with('.') || out.starts_with('_') || out.starts_with('-') {
        out.remove(0);
    }
    out.truncate(60);
    if out.is_empty() { fallback.to_string() } else { out }
}

fn sanitize_prompt_line(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_suite_freezes_and_satisfies_auto_publication_floor() {
        let owner = OwnerScope::new("owner:ws:cli:prx_user").expect("owner");
        let skill = SkillId::parse("release-notes").expect("skill");
        let seed = SuiteSeedSpec {
            owner_scope: owner,
            skill_id: skill.clone(),
            display_name: "Release Notes Auditor".to_string(),
            description: "Audits and writes release checklists".to_string(),
            task_family: "release_checks".to_string(),
            edge_lesson_hint: "Always verify changelog section headers before completion.".to_string(),
            declared_capabilities: vec![
                "native_tool:native:memory_search".to_string(),
                "native_tool:native:web_fetch".to_string(), // must be filtered out because holdout exists!
            ],
        };

        let frozen = synthesize_frozen_suite(&seed).expect("suite freezes cleanly");
        assert_eq!(frozen.digest().len(), 64);
        assert_eq!(frozen.suite().skill_id, skill);
        assert!(frozen.suite().min_cases >= MIN_PUBLICATION_CASES_FLOOR);
        assert_eq!(frozen.cases_of(EvalSplit::Validation).count(), 3);
        assert_eq!(frozen.cases_of(EvalSplit::Holdout).count(), 3);
        assert!(frozen.suite().required_tools.contains(&"memory_search".to_string()));
        assert!(!frozen.suite().required_tools.contains(&"web_fetch".to_string()));
    }

    fn sample_seed() -> SuiteSeedSpec {
        SuiteSeedSpec {
            owner_scope: OwnerScope::new("owner:ws:cli:prx_user").expect("owner"),
            skill_id: SkillId::parse("release-notes").expect("skill"),
            display_name: "Release Notes Auditor".to_string(),
            description: "Audits and writes release checklists".to_string(),
            task_family: "release_checks".to_string(),
            edge_lesson_hint: "Always verify changelog section headers before completion.".to_string(),
            declared_capabilities: vec!["native_tool:native:memory_search".to_string()],
        }
    }

    #[test]
    fn holdout_finalblind_prompts_do_not_leak_expected_hidden_outputs() {
        let seed = sample_seed();
        let frozen = synthesize_frozen_suite(&seed).expect("suite freezes cleanly");
        validate_holdout_prompt_non_leakage(&frozen.suite().cases)
            .expect("synthesized holdout prompts must not leak expected validator values");

        for case in frozen.cases_of(EvalSplit::Holdout) {
            assert!(!case.prompt.contains("STATUS: VERIFIED_HOLD_TRANSFER"));
            assert!(!case.prompt.contains("RECOVERY: COMPLETE_HOLD_BOUNDARY"));
            assert!(!case.prompt.contains("ACK_NO_SKILL_HOLDOUT"));
            for validator in &case.validators {
                if let Validator::ArtifactContains { text, .. } | Validator::ResponseContains { text } = validator {
                    assert!(
                        !case.prompt.contains(text.as_str()),
                        "holdout prompt `{}` leaked expected output `{text}`",
                        case.case_id
                    );
                }
            }
        }

        // Hidden business checks also pass isolation and non-leakage, and reject status-only stubs.
        let checks = synthesize_hidden_business_checks(&seed);
        validate_hidden_checks_split_isolation(&checks)
            .expect("hidden checks isolated across Dev/Promotion/FinalBlind");
        let blind = checks
            .iter()
            .find(|c| c.split == EvalSplit::Holdout)
            .expect("finalblind check exists");
        assert!(evaluate_hidden_business_check(blind, "STATUS: VERIFIED_HOLD_TRANSFER").is_err());
        let expected_checksum = hex::encode(Sha256::digest(b"beta,delta,omega:25"));
        let genuine_json = serde_json::json!({
            "sorted_items": ["beta", "delta", "omega"],
            "item_count": 3,
            "counts_sum": 25,
            "checksum": expected_checksum
        })
        .to_string();
        evaluate_hidden_business_check(blind, &genuine_json).expect("genuine computed JSON passes hidden check");
    }

    #[test]
    fn split_isolation_rejects_overlapping_task_families_and_input_groups_across_splits() {
        let seed = sample_seed();
        let frozen = synthesize_frozen_suite(&seed).expect("suite freezes cleanly");
        validate_split_isolation(&frozen.suite().cases)
            .expect("synthesized Promotion and FinalBlind splits have zero task_family overlap");

        // Overlapping task_family across Dev / Promotion / FinalBlind must be rejected.
        let mut overlapping_cases = frozen.suite().cases.clone();
        let shared_family = overlapping_cases
            .iter()
            .find(|c| c.split == EvalSplit::Validation)
            .expect("validation case")
            .task_family
            .clone();
        overlapping_cases.push(EvalCase {
            case_id: "dev_overlap_01".to_string(),
            split: EvalSplit::Development,
            task_family: shared_family.clone(),
            prompt: "Dev prompt with overlapping family".to_string(),
            fixtures: Vec::new(),
            validators: vec![Validator::ResponseContains { text: "ok".to_string() }],
            expect_skill_read: true,
            critical: false,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        });
        let err = validate_split_isolation(&overlapping_cases)
            .expect_err("overlapping task_family across Dev and Promotion must fail");
        assert!(err.to_string().contains(&shared_family));

        // Overlapping task_family between Promotion and FinalBlind must also fail.
        let mut promo_vs_blind = frozen.suite().cases.clone();
        if let Some(hold_case) = promo_vs_blind.iter_mut().find(|c| c.split == EvalSplit::Holdout) {
            hold_case.task_family = shared_family.clone();
        }
        let err2 = validate_split_isolation(&promo_vs_blind)
            .expect_err("overlapping task_family across Promotion and FinalBlind must fail");
        assert!(err2.to_string().contains("overlaps across splits"));

        // Overlapping hidden_input_group across splits must fail even when task_family differs.
        let mut overlapping_group = frozen.suite().cases.clone();
        overlapping_group.push(EvalCase {
            case_id: "dev_group_overlap".to_string(),
            split: EvalSplit::Development,
            task_family: "dev_unique_family".to_string(),
            prompt: "Dev prompt sharing holdout fixture group".to_string(),
            fixtures: vec![FixtureFile {
                path: "inputs/dev_dup.txt".to_string(),
                content: "hidden_input_group=blind_transfer_01\n".to_string(),
            }],
            validators: vec![Validator::ResponseContains { text: "ok".to_string() }],
            expect_skill_read: true,
            critical: false,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        });
        let err3 = validate_split_isolation(&overlapping_group)
            .expect_err("overlapping hidden_input_group across Dev and FinalBlind must fail");
        assert!(err3.to_string().contains("hidden_input_group"));
    }
}
