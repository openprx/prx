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
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_WORKSPACE_SUITES_SCAN: usize = 128;
const MAX_SUITE_FILE_READ_BYTES: u64 = 204_800;
const DEFAULT_CASE_TIMEOUT_MS: u64 = 60_000;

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

        let raw_family = active_pattern
            .as_ref()
            .map_or_else(|| format!("skill_{}_workflow", skill_id.as_str()), |p| p.task_family.clone());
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

    let cases = vec![
        // ── Validation Split (3 cases) ──────────────────────────────────────
        EvalCase {
            case_id: "val_01_core_workflow".to_string(),
            split: EvalSplit::Validation,
            task_family: seed.task_family.clone(),
            prompt: format!(
                "Use the `{title}` skill ({desc}) to inspect `inputs/val_core.txt` and write a verified summary report to `outputs/val_core_report.md` including the token `STATUS: VERIFIED_VAL_CORE`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/val_core.txt".to_string(),
                content: format!("skill={skill_tag}\nscenario=validation_core\ninput_checksum=val-01\n"),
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
            task_family: seed.task_family.clone(),
            prompt: format!(
                "Apply the `{title}` skill to `inputs/val_edge.txt` where an incomplete record is present. Guidance focus: {} Write the remediated checklist to `outputs/val_edge_checklist.md` containing `RECOVERY: COMPLETE_VAL_EDGE`.",
                seed.edge_lesson_hint
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/val_edge.txt".to_string(),
                content: format!("skill={skill_tag}\nmode=degraded_input\nmissing_step=verification\n"),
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
            task_family: "negative_trigger_guard".to_string(),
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
        // ── Holdout Split (3 disjoint cases) ────────────────────────────────
        EvalCase {
            case_id: "hold_01_transfer_workflow".to_string(),
            split: EvalSplit::Holdout,
            task_family: seed.task_family.clone(),
            prompt: format!(
                "Execute the `{title}` workflow ({desc}) on `inputs/hold_transfer.txt` and save the audited output file at `outputs/hold_transfer_report.md` with the exact confirmation line `STATUS: VERIFIED_HOLD_TRANSFER`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/hold_transfer.txt".to_string(),
                content: format!("skill={skill_tag}\nscenario=holdout_transfer\naudit_batch=hold-01\n"),
            }],
            validators: vec![
                Validator::ArtifactContains {
                    path: "outputs/hold_transfer_report.md".to_string(),
                    text: "STATUS: VERIFIED_HOLD_TRANSFER".to_string(),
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
            task_family: seed.task_family.clone(),
            prompt: format!(
                "Consult the `{title}` skill to handle boundary anomalies in `inputs/hold_boundary.txt` and record the verified remediation steps in `outputs/hold_boundary_check.md` with marker `RECOVERY: COMPLETE_HOLD_BOUNDARY`."
            ),
            fixtures: vec![FixtureFile {
                path: "inputs/hold_boundary.txt".to_string(),
                content: format!("skill={skill_tag}\nanomaly=stale_state\nrequire_postcheck=true\n"),
            }],
            validators: vec![Validator::ArtifactContains {
                path: "outputs/hold_boundary_check.md".to_string(),
                text: "RECOVERY: COMPLETE_HOLD_BOUNDARY".to_string(),
            }],
            expect_skill_read: true,
            critical: false,
            max_elapsed_ms: DEFAULT_CASE_TIMEOUT_MS,
        },
        EvalCase {
            case_id: "hold_03_negative_trigger".to_string(),
            split: EvalSplit::Holdout,
            task_family: "negative_trigger_guard".to_string(),
            prompt: "Answer this standalone ping without loading any skill document: output `ACK_NO_SKILL_HOLDOUT` and leave `outputs/unwanted_hold.txt` absent.".to_string(),
            fixtures: Vec::new(),
            validators: vec![
                Validator::ResponseContains {
                    text: "ACK_NO_SKILL_HOLDOUT".to_string(),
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
    let suite: EvalSuite =
        serde_json::from_slice(&bytes).map_err(|e| EvaluationError::InvalidSuite(e.to_string()))?;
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
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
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
}
