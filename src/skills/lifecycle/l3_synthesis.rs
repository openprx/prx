//! L3 controlled executable skill synthesis from `FailureClass::MissingSkill` patterns.
//!
//! Bridges repeated uncovered root-task patterns (`KnowledgePattern::usable_for_new_skill`)
//! into audited SL11 executable skill bundles through a four-stage fail-closed pipeline:
//!
//! 1. **Pre-flight Gates**: Requires `[skills_lifecycle] enabled = true`,
//!    `allow_executable_proposals = true`, and `SideEffectGate`
//!    authorization at [`ResourceRiskLevel::High`].
//! 2. **Bounded `xin/coord` Worktree Allocation**: Configures a 1-slot `rsi_l3_worktree`
//!    resource pool under project `prx-rsi-l3-synthesis`, claims a `lease_epoch`-fenced
//!    task (`dev_actor = "rsi-l3-synthesizer"`), and writes an SL11-compliant executable
//!    bundle (`SKILL.md`, `SKILL.toml`, `0700` `scripts/<tool>.sh`, and provenance JSON)
//!    inside `<workspace>/self/skill-lifecycle/worktrees/<run_id>/<skill_slug>/`.
//! 3. **Stage 3 Dev Delivery & Independent Stage 4 Real-Runtime `qa_gate`**:
//!    Records [`DevDeliveryInput`] (`pending_qa`), copies the candidate bundle into an
//!    ephemeral QA scratch directory, executes POSIX `sh -n` syntax validation plus
//!    `--self-test` smoke verification through [`ShellProcessAdapter::execute_joined`]
//!    (stripped environment + process-group teardown), re-verifies post-run bundle
//!    digest immutability, and submits the verdict to [`evaluate_qa_gate`] under a
//!    distinct `qa_actor = "rsi-l3-qa-verifier"` (`verification_mode = "real_runtime"`).
//! 4. **Shadow Staging vs. Auto Publication + `FrozenSuite` Bootstrap**:
//!    In `Shadow` mode (or without `publish`), leaves the QA-accepted bundle staged with
//!    its exact `RevisionId` for `prx skills lifecycle import-executable`. In `Auto` mode
//!    when publication is requested, imports via [`SkillsLifecycleService::import_executable`],
//!    synthesizes a deterministic 6-case [`FrozenSuite`], registers its digest through
//!    [`ConfigTransactions`], and persists an idempotent synthesis receipt.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::bundle::Bundle;
use super::executable::review_executable_bundle;
use super::knowledge::{FailureClass, KnowledgePattern, PatternId};
use super::l3_bundles::{
    L3BundleKind, SynthesizedBundlePlan, build_extended_l3_bundle_plan, run_extended_bundle_qa_checks,
};
use super::service::{LifecycleMode, ServiceError, SkillsLifecycleService};
use super::suite_generator::write_suite_json_private;
use super::types::{RevisionId, SkillId};
use super::{ProposerModel, TallyCounters};
use crate::config::Config;
use crate::config::manage::{ApplyOptions, ConfigActor, ConfigChange, ConfigTransactions};
use crate::config::skills_lifecycle::SkillSuiteRegistration;
use crate::runtime::evolution_model::{EvolutionModel, EvolutionPurpose};
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest};
use crate::security::SideEffectGate;
use crate::security::policy::ResourceRiskLevel;
use crate::xin::store::{
    ClaimProjectTaskInput, ClaimProjectTaskOutcome, DevDeliveryInput, LifecycleReceiptOutcome, QaEvaluationInput,
    RegisterProjectTaskSpec, claim_project_task, configure_slot_pool, evaluate_qa_gate, record_dev_delivery,
    register_project_tasks,
};

/// Dedicated `xin/coord` project governing L3 executable synthesis worktrees.
pub const L3_COORD_PROJECT_ID: &str = "prx-rsi-l3-synthesis";
/// Bounded 1-slot `xin/coord` resource pool ensuring serialized worktree synthesis.
pub const L3_COORD_RESOURCE_POOL: &str = "rsi_l3_worktree";
/// Stage 3 developer actor recorded on `record_dev_delivery`.
pub const L3_DEV_ACTOR: &str = "rsi-l3-synthesizer";
/// Independent Stage 4 QA verifier actor (`!= L3_DEV_ACTOR`) enforced by `evaluate_qa_gate`.
pub const L3_QA_ACTOR: &str = "rsi-l3-qa-verifier";

const L3_QA_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SYNTHESIZED_SCRIPT_BYTES: usize = 32 * 1024;

/// Static destructive/privilege/exfiltration substrings forbidden inside synthesized L3 scripts.
const FORBIDDEN_SCRIPT_PATTERNS: &[&str] = &[
    "rm -rf /",
    "mkfs",
    "dd if=",
    "chmod 777",
    "chmod -R 777",
    "chown ",
    "sudo ",
    "su -",
    "su root",
    "| sh",
    "|sh",
    "| bash",
    "|bash",
    "nc -e",
    "/dev/tcp/",
    "eval ",
    ":(){",
    ".openprx",
    "config.toml",
];

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const PRIVATE_EXEC_MODE: u32 = 0o700;

/// Persistent receipt written to `<workspace>/self/skill-lifecycle/l3_synthesized/<pattern_id>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3SynthesisOutcome {
    pub pattern_id: String,
    pub task_family: String,
    pub xin_project_id: String,
    pub xin_task_id: String,
    pub xin_run_id: String,
    pub worktree_bundle_dir: String,
    pub tool_name: String,
    pub script_rel_path: String,
    #[serde(default)]
    pub bundle_kind: String,
    #[serde(default)]
    pub bundle_files: Vec<String>,
    pub candidate_revision: String,
    pub used_evolution_model: bool,
    pub qa_passed: bool,
    pub qa_verdict: String,
    pub qa_summary: String,
    pub published: bool,
    pub published_skill_id: Option<String>,
    pub published_generation: Option<u64>,
    pub suite_digest: Option<String>,
    pub suite_path: Option<String>,
    pub gate_denied: bool,
    pub gate_reason: Option<String>,
    pub synthesized_at: String,
}

/// Summary of a scheduled L3 synthesis pass over active `MissingSkill` patterns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3SynthesisCycleReport {
    pub patterns_considered: usize,
    pub executables_synthesized: usize,
    pub executables_qa_passed: usize,
    pub executables_published: usize,
    pub skipped_already_synthesized: usize,
    pub outcomes: Vec<L3SynthesisOutcome>,
}

impl SkillsLifecycleService {
    /// Active `FailureClass::MissingSkill` patterns qualifying for new-skill synthesis.
    pub fn active_missing_skill_patterns(&self) -> Result<Vec<KnowledgePattern>, ServiceError> {
        self.require_enabled()?;
        let patterns = self.store.active_patterns()?;
        Ok(patterns
            .into_iter()
            .filter(KnowledgePattern::usable_for_new_skill)
            .collect())
    }

    /// Load and validate one specific `MissingSkill` pattern by id.
    pub fn read_missing_skill_pattern(&self, id: &PatternId) -> Result<KnowledgePattern, ServiceError> {
        self.require_enabled()?;
        let pattern = self
            .store
            .read_pattern(id)?
            .ok_or_else(|| ServiceError::Settings(format!("knowledge pattern {id} was not found")))?;
        if pattern.failure_class != FailureClass::MissingSkill || !pattern.usable_for_new_skill() {
            return Err(ServiceError::Settings(format!(
                "pattern {id} (class {:?}, distinct_tasks={}) does not qualify for MissingSkill synthesis",
                pattern.failure_class, pattern.confidence_basis.distinct_tasks
            )));
        }
        Ok(pattern)
    }
}

fn l3_worktrees_root(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("skill-lifecycle").join("worktrees")
}

fn l3_receipt_path(workspace_dir: &Path, pattern_id: &PatternId) -> PathBuf {
    workspace_dir
        .join("self")
        .join("skill-lifecycle")
        .join("l3_synthesized")
        .join(format!("{}.json", pattern_id.as_str()))
}

fn sanitize_slug(raw: &str, fallback: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('-');
            prev_sep = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches(['-', '_']);
    if trimmed.is_empty() {
        fallback.to_string()
    } else if trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        trimmed.to_string()
    } else {
        format!("s-{trimmed}")
    }
}

fn derive_skill_and_tool_slugs(pattern: &KnowledgePattern, requested_skill: Option<&str>) -> Result<(String, String)> {
    let skill_slug = if let Some(explicit) = requested_skill {
        let parsed =
            SkillId::parse(explicit.trim()).with_context(|| format!("invalid requested --skill slug '{explicit}'"))?;
        let mut s = parsed.as_str().to_string();
        if s.len() > 40 {
            s.truncate(40);
            s = s.trim_end_matches(['-', '_']).to_string();
        }
        s
    } else {
        let family_slug = sanitize_slug(&pattern.task_family, "missing-skill", 26);
        let suffix: String = pattern.pattern_id.as_str().chars().take(8).collect();
        sanitize_slug(&format!("rsi-{family_slug}-{suffix}"), "rsi-skill", 40)
    };

    let tool_base = sanitize_slug(&pattern.task_family, "workflow", 24).replace('-', "_");
    let tool_name = format!("run_{tool_base}");
    Ok((skill_slug, tool_name))
}

/// Deterministically validate synthesized script text before staging it inside an SL11 bundle.
pub fn validate_synthesized_script_safety(script: &str) -> Result<()> {
    if script.is_empty() || script.len() > MAX_SYNTHESIZED_SCRIPT_BYTES {
        bail!(
            "synthesized script byte length {} outside allowed 1..={MAX_SYNTHESIZED_SCRIPT_BYTES} range",
            script.len()
        );
    }
    if script.contains('\0') {
        bail!("synthesized script contains NUL byte");
    }
    let first_line = script.lines().next().unwrap_or_default().trim();
    if first_line != "#!/bin/sh" && first_line != "#!/usr/bin/env sh" {
        bail!("synthesized script must begin with POSIX `#!/bin/sh` or `#!/usr/bin/env sh` shebang");
    }
    if !script.contains("set -eu") {
        bail!("synthesized script must enable `set -eu` fail-fast mode");
    }
    if !script.contains("--self-test") {
        bail!("synthesized script must implement a deterministic `--self-test` verification branch");
    }
    for forbidden in FORBIDDEN_SCRIPT_PATTERNS {
        if script.contains(forbidden) {
            bail!("synthesized script contains forbidden high-risk token `{forbidden}`");
        }
    }
    Ok(())
}

fn deterministic_fallback_script(tool_name: &str, pattern: &KnowledgePattern) -> String {
    let safe_family: String = pattern
        .task_family
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.'))
        .take(64)
        .collect();
    let safe_statement: String = pattern
        .statement
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.' | ',' | ':'))
        .take(140)
        .collect();
    format!(
        "#!/bin/sh\n\
set -eu\n\
\n\
TOOL_NAME=\"{tool_name}\"\n\
TASK_FAMILY=\"{safe_family}\"\n\
LESSON_SUMMARY=\"{safe_statement}\"\n\
\n\
case \"${{1:-}}\" in\n\
  --self-test)\n\
    printf '{{\"status\":\"ok\",\"mode\":\"self_test\",\"tool\":\"%s\",\"task_family\":\"%s\"}}\\n' \"$TOOL_NAME\" \"$TASK_FAMILY\"\n\
    exit 0\n\
    ;;\n\
  --help|-h)\n\
    printf 'Usage: %s [--self-test | --help | <json-or-text-args>]\\n' \"$TOOL_NAME\"\n\
    exit 0\n\
    ;;\n\
esac\n\
\n\
INPUT_PAYLOAD=\"${{*:-}}\"\n\
printf '{{\"status\":\"ok\",\"tool\":\"%s\",\"task_family\":\"%s\",\"guidance\":\"%s\",\"input_bytes\":%d}}\\n' \\\n\
  \"$TOOL_NAME\" \"$TASK_FAMILY\" \"$LESSON_SUMMARY\" \"${{#INPUT_PAYLOAD}}\"\n"
    )
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map_or(rest, |idx| rest.get(idx + 1..).unwrap_or_default());
        if let Some(end) = after_lang.rfind("```") {
            return after_lang.get(..end).unwrap_or(after_lang).trim().to_string();
        }
    }
    trimmed.to_string()
}

async fn synthesize_script_body(config: &Config, tool_name: &str, pattern: &KnowledgePattern) -> (String, bool) {
    if let Ok(model) = EvolutionModel::from_config(config, EvolutionPurpose::ScriptProposer) {
        let lesson_block = crate::self_system::evolution::render_lesson_context(
            &config.workspace_dir,
            &["shell", "l3", &pattern.task_family],
            5,
            1200,
        )
        .ok()
        .flatten();
        let negative_block = crate::self_system::evolution::render_negative_constraints(
            &config.workspace_dir,
            crate::self_system::evolution::NegativeDomain::L3Executable,
            &[&pattern.task_family, tool_name],
            5,
        )
        .ok()
        .flatten();
        let system = "You synthesize minimal, deterministic, safe POSIX /bin/sh scripts for OpenPRX SL11 executable skill bundles.";
        let mut prompt = format!(
            "Synthesize a minimal, safe POSIX `/bin/sh` script for tool `{tool_name}` addressing repeated uncovered task family `{}`.\n\
             Pattern statement: {}\n\
             Requirements:\n\
             1. Line 1 MUST be `#!/bin/sh` and include `set -eu`.\n\
             2. Must handle `--self-test` by printing a single JSON status line and exiting 0 without network calls or mutations outside current directory.\n\
             3. Must NOT invoke destructive commands, privilege escalation, or touch configuration files.\n\
             Output ONLY the raw script text.",
            pattern.task_family, pattern.statement
        );
        if let Some(lessons) = lesson_block {
            prompt.push_str("\n\n");
            prompt.push_str(&lessons);
        }
        if let Some(negatives) = negative_block {
            prompt.push_str("\n\n");
            prompt.push_str(&negatives);
        }
        let tally = Arc::new(TallyCounters::default());
        let model_reply = if crate::runtime::turn_cleanup::current_tracker().is_some() {
            model.complete(system, &prompt, tally).await.ok()
        } else if let Ok(cleanup) =
            crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
        {
            cleanup
                .run(async {
                    model
                        .complete(system, &prompt, tally)
                        .await
                        .map_err(|err| anyhow::anyhow!("evolution model call failed: {err:?}"))
                })
                .await
                .ok()
        } else {
            None
        };
        if let Some(reply) = model_reply {
            let candidate = format!("{}\n", strip_code_fences(&reply.text));
            if validate_synthesized_script_safety(&candidate).is_ok() {
                return (candidate, true);
            }
        }
    }
    (deterministic_fallback_script(tool_name, pattern), false)
}

fn write_private_dir(path: &Path) -> Result<()> {
    crate::util::create_private_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", path.display()))?;
    }
    Ok(())
}

fn write_private_bytes(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        write_private_dir(parent)?;
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(if executable {
            PRIVATE_EXEC_MODE
        } else {
            PRIVATE_FILE_MODE
        });
    }
    let mut file = opts
        .open(path)
        .with_context(|| format!("failed opening {} for private write", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("failed writing {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if executable {
            PRIVATE_EXEC_MODE
        } else {
            PRIVATE_FILE_MODE
        };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("failed setting {:04o} on {}", mode, path.display()))?;
    }
    Ok(())
}

fn toml_escape_basic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn build_skill_markdown(
    display_name: &str,
    description: &str,
    tool_name: &str,
    script_rel_path: &str,
    pattern: &KnowledgePattern,
) -> String {
    let applicability = if pattern.applicability.is_empty() {
        format!(
            "- Tasks in family `{}` requiring structured workflow automation.",
            pattern.task_family
        )
    } else {
        pattern
            .applicability
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let exceptions = if pattern.exceptions.is_empty() {
        "- Do not invoke when a dedicated native read-only tool already satisfies the request.".to_string()
    } else {
        pattern
            .exceptions
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "---\n\
name: \"{}\"\n\
description: \"{}\"\n\
required-tools: [filesystem:native:shell]\n\
---\n\
\n\
# {}\n\
\n\
Synthesized L3 executable skill addressing repeated uncovered task family `{}` (pattern `{}`).\n\
\n\
## Core Guidance\n\
\n\
{}\n\
\n\
## Applicability\n\
\n\
{}\n\
\n\
## Exceptions & Safety Boundaries\n\
\n\
{}\n\
\n\
## Declared Script Tool\n\
\n\
- Tool: `{}` (`{}`)\n\
- Supports `--self-test` for deterministic health verification and structured arguments during task execution.\n",
        toml_escape_basic(display_name),
        toml_escape_basic(description),
        display_name,
        pattern.task_family,
        pattern.pattern_id.as_str(),
        pattern.statement.trim(),
        applicability,
        exceptions,
        tool_name,
        script_rel_path,
    )
}

fn build_skill_toml(display_name: &str, description: &str, tool_name: &str, script_rel_path: &str) -> String {
    let esc_name = toml_escape_basic(display_name);
    let esc_desc = toml_escape_basic(description);
    format!(
        "[skill]\n\
name = \"{esc_name}\"\n\
description = \"{esc_desc}\"\n\
version = \"0.1.0\"\n\
required-tools = [\"filesystem:native:shell\"]\n\
\n\
[[tools]]\n\
name = \"{tool_name}\"\n\
description = \"Execute {esc_name} structured helper script\"\n\
kind = \"script\"\n\
command = \"{script_rel_path}\"\n"
    )
}

fn copy_bundle_to_qa_scratch(bundle: &Bundle, scratch_dir: &Path) -> Result<()> {
    for entry in bundle.files() {
        let dest = scratch_dir.join(entry.path());
        write_private_bytes(&dest, entry.bytes(), entry.is_executable())?;
    }
    Ok(())
}

async fn run_real_runtime_qa_verification(
    config: &Config,
    worktree_bundle_dir: &Path,
    expected_revision: &RevisionId,
    script_rel_path: &str,
    extended_plan: Option<&SynthesizedBundlePlan>,
) -> Result<(bool, String, serde_json::Value)> {
    let pre_bundle = Bundle::from_dir(worktree_bundle_dir).context("QA failed reading staged worktree bundle")?;
    if pre_bundle.revision_id() != expected_revision {
        return Ok((
            false,
            format!(
                "worktree bundle digest drifted before QA (expected {expected_revision}, found {})",
                pre_bundle.revision_id()
            ),
            serde_json::json!({
                "stage": "pre_bundle_digest",
                "expected_revision": expected_revision.to_string(),
                "actual_revision": pre_bundle.revision_id().to_string(),
            }),
        ));
    }
    let review = match review_executable_bundle(&pre_bundle) {
        Ok(rev) => rev,
        Err(err) => {
            return Ok((
                false,
                format!("SL11 executable bundle review failed: {err}"),
                serde_json::json!({
                    "stage": "sl11_review",
                    "error": err.to_string(),
                }),
            ));
        }
    };

    let qa_scratch = tempfile::Builder::new()
        .prefix("prx-l3-qa-")
        .tempdir_in(&config.workspace_dir)
        .context("failed creating isolated L3 QA scratch directory")?;
    copy_bundle_to_qa_scratch(&pre_bundle, qa_scratch.path())?;

    let adapter = ShellProcessAdapter::from_config_filtered(config)
        .context("failed initializing filtered ShellProcessAdapter for L3 QA")?;

    if let Some(plan) = extended_plan {
        let (ext_ok, ext_summary, ext_evidence) =
            run_extended_bundle_qa_checks(config, &adapter, qa_scratch.path(), plan).await?;
        if !ext_ok {
            return Ok((false, ext_summary, ext_evidence));
        }
        let post_bundle =
            Bundle::from_dir(worktree_bundle_dir).context("QA failed re-reading staged worktree bundle")?;
        if post_bundle.revision_id() != expected_revision {
            return Ok((
                false,
                format!(
                    "staged worktree bundle mutated during QA (expected {expected_revision}, found {})",
                    post_bundle.revision_id()
                ),
                serde_json::json!({
                    "stage": "post_bundle_immutability",
                    "expected_revision": expected_revision.to_string(),
                    "actual_revision": post_bundle.revision_id().to_string(),
                }),
            ));
        }
        return Ok((
            true,
            format!(
                "SL11 review ({} tool(s)) and {ext_summary} with immutable revision {expected_revision}",
                review.tools.len()
            ),
            serde_json::json!({
                "verification_mode": "real_runtime",
                "candidate_revision": expected_revision.to_string(),
                "declared_tools": review.tools.len(),
                "executable_digests": review.executables.len(),
                "extended_qa": ext_evidence,
                "post_run_revision_immutable": true,
            }),
        ));
    }

    let syntax_cmd = format!("sh -n {script_rel_path}");
    let syntax_outcome = crate::tools::effective_autonomy::scope(
        config.autonomy.level,
        adapter.execute_joined(ShellProcessRequest {
            command: &syntax_cmd,
            workspace_dir: qa_scratch.path(),
            timeout: Some(L3_QA_TIMEOUT),
            cancellation: None,
        }),
    )
    .await;

    let syntax_res = match syntax_outcome {
        Ok(out) => out,
        Err(err) => {
            return Ok((
                false,
                format!("POSIX syntax verification failed to execute: {err}"),
                serde_json::json!({
                    "stage": "posix_syntax",
                    "error": err.to_string(),
                }),
            ));
        }
    };
    if !syntax_res.status.success() {
        return Ok((
            false,
            format!(
                "POSIX `sh -n` rejected synthesized script (code {:?}): {}",
                syntax_res.status.code(),
                syntax_res.stderr.trim()
            ),
            serde_json::json!({
                "stage": "posix_syntax",
                "exit_code": syntax_res.status.code(),
                "stderr": syntax_res.stderr,
            }),
        ));
    }

    let smoke_cmd = format!("sh {script_rel_path} --self-test");
    let smoke_outcome = crate::tools::effective_autonomy::scope(
        config.autonomy.level,
        adapter.execute_joined(ShellProcessRequest {
            command: &smoke_cmd,
            workspace_dir: qa_scratch.path(),
            timeout: Some(L3_QA_TIMEOUT),
            cancellation: None,
        }),
    )
    .await;

    let smoke_res = match smoke_outcome {
        Ok(out) => out,
        Err(err) => {
            return Ok((
                false,
                format!("`--self-test` real-runtime execution failed: {err}"),
                serde_json::json!({
                    "stage": "self_test_runtime",
                    "error": err.to_string(),
                }),
            ));
        }
    };

    if !smoke_res.status.success()
        || smoke_res.stdout_truncated
        || smoke_res.stderr_truncated
        || smoke_res.output_held_by_background
        || smoke_res.stdout.trim().is_empty()
    {
        return Ok((
            false,
            format!(
                "`--self-test` runtime gate rejected output (success={}, held_bg={}, stdout_empty={})",
                smoke_res.status.success(),
                smoke_res.output_held_by_background,
                smoke_res.stdout.trim().is_empty()
            ),
            serde_json::json!({
                "stage": "self_test_runtime",
                "exit_code": smoke_res.status.code(),
                "stdout": smoke_res.stdout,
                "stderr": smoke_res.stderr,
                "output_held_by_background": smoke_res.output_held_by_background,
            }),
        ));
    }

    // Re-verify staged worktree bundle immutability after QA execution.
    let post_bundle = Bundle::from_dir(worktree_bundle_dir).context("QA failed re-reading staged worktree bundle")?;
    if post_bundle.revision_id() != expected_revision {
        return Ok((
            false,
            format!(
                "staged worktree bundle mutated during QA (expected {expected_revision}, found {})",
                post_bundle.revision_id()
            ),
            serde_json::json!({
                "stage": "post_bundle_immutability",
                "expected_revision": expected_revision.to_string(),
                "actual_revision": post_bundle.revision_id().to_string(),
            }),
        ));
    }

    let stdout_sha256 = hex::encode(Sha256::digest(smoke_res.stdout.as_bytes()));
    Ok((
        true,
        format!(
            "SL11 review ({} tool), POSIX `sh -n`, and isolated `--self-test` passed with immutable revision {}",
            review.tools.len(),
            expected_revision
        ),
        serde_json::json!({
            "verification_mode": "real_runtime",
            "candidate_revision": expected_revision.to_string(),
            "declared_tools": review.tools.len(),
            "executable_digests": review.executables.len(),
            "posix_syntax_exit": 0,
            "self_test_exit": 0,
            "self_test_stdout_sha256": stdout_sha256,
            "self_test_stdout_preview": smoke_res.stdout.trim(),
            "post_run_revision_immutable": true,
        }),
    ))
}

async fn register_and_install_synthesized_suite(
    config: &Config,
    skill_id: &SkillId,
    frozen: &super::suite::FrozenSuite,
) -> Result<bool> {
    let digest = frozen.digest().to_owned();
    let mut updated = config.clone();
    if let Some(existing) = updated
        .skills_lifecycle
        .suites
        .iter_mut()
        .find(|entry| entry.skill_id == skill_id.as_str())
    {
        existing.suite_digest.clone_from(&digest);
    } else {
        updated.skills_lifecycle.suites.push(SkillSuiteRegistration {
            skill_id: skill_id.to_string(),
            suite_digest: digest,
        });
    }

    if config.config_path.exists() {
        let tx = ConfigTransactions::new(crate::config::new_shared(config.clone())).deferring_activation();
        let plan = tx.plan(ConfigChange::Structured(Box::new(updated.clone()))).await?;
        let revision = plan.planned_revision().map(str::to_owned);
        tx.apply(
            plan,
            ConfigActor::Cli,
            ApplyOptions {
                expected_revision: revision.as_deref(),
                confirm_high_risk: true,
                confirmed_revision: revision.as_deref(),
            },
        )
        .await?;
    }

    match crate::skills::lifecycle_runtime::open_service(&updated.workspace_dir, &updated.skills_lifecycle) {
        Ok(Some(refreshed)) => {
            let frozen_copy = frozen.clone();
            let installed =
                crate::runtime::blocking::spawn_blocking(move || refreshed.install_operator_suite(&frozen_copy))
                    .await
                    .context("suite install worker failed")?;
            match installed {
                Ok(_) => Ok(true),
                Err(err) => {
                    tracing::warn!(
                        skill_id = %skill_id,
                        %err,
                        "L3 synthesized FrozenSuite registered in config but store installation failed"
                    );
                    Ok(false)
                }
            }
        }
        Ok(None) => {
            tracing::warn!(
                skill_id = %skill_id,
                "L3 synthesized FrozenSuite registered in config but lifecycle service is disabled; skipping immediate install"
            );
            Ok(false)
        }
        Err(err) => {
            tracing::warn!(
                skill_id = %skill_id,
                %err,
                "L3 synthesized FrozenSuite registered in config but reopening lifecycle service failed"
            );
            Ok(false)
        }
    }
}

struct WorktreeCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl WorktreeCleanupGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WorktreeCleanupGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Synthesize, QA-verify, and stage (or publish) an executable skill bundle for one
/// `FailureClass::MissingSkill` [`KnowledgePattern`] inside an isolated `xin/coord` worktree.
pub async fn synthesize_executable_skill_for_pattern(
    config: &Config,
    service: &Arc<SkillsLifecycleService>,
    pattern: &KnowledgePattern,
    requested_skill_slug: Option<&str>,
    publish_requested: bool,
) -> Result<L3SynthesisOutcome> {
    synthesize_executable_skill_with_kind(
        config,
        service,
        pattern,
        requested_skill_slug,
        L3BundleKind::Script,
        publish_requested,
    )
    .await
}

/// Synthesize, QA-verify, and stage (or publish) an SL11 executable skill bundle of the
/// requested [`L3BundleKind`] (`script`, `multi-file`, or local stdio `mcp`) inside an
/// isolated `xin/coord` worktree.
pub async fn synthesize_executable_skill_with_kind(
    config: &Config,
    service: &Arc<SkillsLifecycleService>,
    pattern: &KnowledgePattern,
    requested_skill_slug: Option<&str>,
    bundle_kind: L3BundleKind,
    publish_requested: bool,
) -> Result<L3SynthesisOutcome> {
    if !config.skills_lifecycle.enabled {
        bail!("L3 executable synthesis requires `[skills_lifecycle] enabled = true`");
    }
    if !config.skills_lifecycle.allow_executable_proposals {
        bail!("L3 executable synthesis requires `[skills_lifecycle] allow_executable_proposals = true`");
    }
    if pattern.failure_class != FailureClass::MissingSkill || !pattern.usable_for_new_skill() {
        bail!(
            "pattern {} is not an eligible MissingSkill pattern for L3 executable synthesis",
            pattern.pattern_id
        );
    }

    let (skill_slug, tool_name) = derive_skill_and_tool_slugs(pattern, requested_skill_slug)?;
    let run_id = format!("l3-run-{}", Uuid::new_v4().simple());
    let pat_prefix: String = pattern.pattern_id.as_str().chars().take(10).collect();
    let run_suffix = &run_id[run_id.len().saturating_sub(8)..];
    let xin_task_id = format!("l3-synth-{pat_prefix}-{run_suffix}");

    let worktree_run_dir = l3_worktrees_root(&config.workspace_dir).join(&run_id);
    let worktree_bundle_dir = worktree_run_dir.join(&skill_slug);

    // High-risk SideEffectGate check before allocating tasks or writing scripts.
    let security_policy = crate::runtime::bootstrap::build_security_policy(config);
    let gate_op = format!("l3_executable_synthesis:{}", pattern.pattern_id.as_str());
    if let Err(reason) = SideEffectGate::new(security_policy.as_ref()).authorize_resource_operation(
        "skills_lifecycle",
        &gate_op,
        ResourceRiskLevel::High,
        None,
    ) {
        return Ok(L3SynthesisOutcome {
            pattern_id: pattern.pattern_id.to_string(),
            task_family: pattern.task_family.clone(),
            xin_project_id: L3_COORD_PROJECT_ID.to_string(),
            xin_task_id,
            xin_run_id: run_id,
            worktree_bundle_dir: worktree_bundle_dir.display().to_string(),
            tool_name,
            script_rel_path: String::new(),
            bundle_kind: bundle_kind.as_str().to_string(),
            bundle_files: Vec::new(),
            candidate_revision: String::new(),
            used_evolution_model: false,
            qa_passed: false,
            qa_verdict: "skipped_gate_denied".to_string(),
            qa_summary: "blocked by autonomy SideEffectGate before worktree synthesis".to_string(),
            published: false,
            published_skill_id: None,
            published_generation: None,
            suite_digest: None,
            suite_path: None,
            gate_denied: true,
            gate_reason: Some(reason),
            synthesized_at: Utc::now().to_rfc3339(),
        });
    }

    // Configure bounded 1-slot xin/coord resource pool, register mandatory real_runtime QA task,
    // and claim fenced synthesis task.
    configure_slot_pool(config, L3_COORD_PROJECT_ID, L3_COORD_RESOURCE_POOL, 1, None)
        .context("failed configuring xin/coord rsi_l3_worktree slot pool")?;
    let task_title = format!("L3 executable synthesis for {}", pattern.task_family);
    register_project_tasks(
        config,
        L3_COORD_PROJECT_ID,
        &[RegisterProjectTaskSpec {
            task_id: xin_task_id.clone(),
            name: task_title.clone(),
            description: Some(pattern.statement.clone()),
            priority: 2,
            assignee_session_key: None,
            owner_id: config.skills_lifecycle.owner_scope.clone(),
            acceptance_criteria: Some(
                "SL11 deterministic executable bundle review + real_runtime sh -n and --self-test".to_string(),
            ),
            depends_on: Vec::new(),
            resource_pool: Some(L3_COORD_RESOURCE_POOL.to_string()),
            qa_mode_required: Some("real_runtime".to_string()),
            cancellable: true,
            notify_session_key: None,
        }],
    )
    .context("failed registering xin/coord L3 synthesis task")?;

    let claim_outcome = claim_project_task(
        config,
        ClaimProjectTaskInput {
            project_id: L3_COORD_PROJECT_ID.to_string(),
            task_id: Some(xin_task_id.clone()),
            name: Some(task_title),
            description: Some(pattern.statement.clone()),
            priority: 2,
            controller_id: L3_DEV_ACTOR.to_string(),
            assignee_session_key: None,
            owner_id: config.skills_lifecycle.owner_scope.clone(),
            lease_ttl_secs: Some(300),
            evidence_json: None,
            handoff_json: None,
            resource_pool: Some(L3_COORD_RESOURCE_POOL.to_string()),
            run_id: Some(run_id.clone()),
            cancellable: Some(true),
        },
    )
    .context("failed claiming xin/coord L3 synthesis task")?;

    let claimed_task = match claim_outcome {
        ClaimProjectTaskOutcome::Claimed { task, .. } => task,
        ClaimProjectTaskOutcome::SlotBusy {
            pool_name,
            active_slots,
            max_slots,
            ..
        } => {
            bail!("xin/coord resource pool `{pool_name}` is busy ({active_slots}/{max_slots} active worktree slots)");
        }
        ClaimProjectTaskOutcome::ProjectPaused { project_id, reason } => {
            bail!(
                "xin/coord project `{project_id}` is paused ({})",
                reason.unwrap_or_else(|| "no reason recorded".to_string())
            );
        }
        other => {
            bail!("xin/coord refused L3 task claim: {other:?}");
        }
    };

    // Synthesize SL11 bundle files inside the isolated worktree directory.
    let display_name = skill_slug.clone();
    let description = format!(
        "Synthesized executable helper for {} ({})",
        pattern.task_family,
        pattern.statement.chars().take(96).collect::<String>().trim()
    );
    let synthesized_at = Utc::now().to_rfc3339();

    let (script_rel_path, used_evolution_model, extended_plan, staged_file_paths) = match bundle_kind {
        L3BundleKind::Script => {
            let (script_body, used_model) = synthesize_script_body(config, &tool_name, pattern).await;
            validate_synthesized_script_safety(&script_body)?;
            let script_rel = format!("scripts/{tool_name}.sh");
            let skill_md = build_skill_markdown(&display_name, &description, &tool_name, &script_rel, pattern);
            let skill_toml = build_skill_toml(&display_name, &description, &tool_name, &script_rel);
            let provenance_json = serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": 1,
                "origin": "prx-rsi-l3-synthesis",
                "bundle_kind": bundle_kind.as_str(),
                "pattern_id": pattern.pattern_id.as_str(),
                "task_family": pattern.task_family,
                "distinct_tasks": pattern.confidence_basis.distinct_tasks,
                "xin_project_id": L3_COORD_PROJECT_ID,
                "xin_task_id": xin_task_id,
                "xin_run_id": run_id,
                "used_evolution_model": used_model,
                "synthesized_at": synthesized_at,
            }))?;

            let files = vec![
                ("SKILL.md".to_string(), skill_md.into_bytes(), false),
                ("SKILL.toml".to_string(), skill_toml.into_bytes(), false),
                (script_rel.clone(), script_body.into_bytes(), true),
                (
                    "references/prx-l3-synthesis-provenance.json".to_string(),
                    provenance_json,
                    false,
                ),
            ];
            (script_rel, used_model, None, files)
        }
        L3BundleKind::MultiFile | L3BundleKind::Mcp => {
            let plan =
                build_extended_l3_bundle_plan(config, bundle_kind, &display_name, &description, &tool_name, pattern)
                    .await?;
            let provenance_json = serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": 1,
                "origin": "prx-rsi-l3-synthesis",
                "bundle_kind": bundle_kind.as_str(),
                "pattern_id": pattern.pattern_id.as_str(),
                "task_family": pattern.task_family,
                "distinct_tasks": pattern.confidence_basis.distinct_tasks,
                "xin_project_id": L3_COORD_PROJECT_ID,
                "xin_task_id": xin_task_id,
                "xin_run_id": run_id,
                "used_evolution_model": plan.used_evolution_model,
                "synthesized_at": synthesized_at,
            }))?;
            let mut files: Vec<(String, Vec<u8>, bool)> = plan
                .files
                .iter()
                .map(|f| (f.rel_path.clone(), f.bytes.clone(), f.executable))
                .collect();
            files.push((
                "references/prx-l3-synthesis-provenance.json".to_string(),
                provenance_json,
                false,
            ));
            let primary = plan.primary_script_rel_path.clone();
            let used_model = plan.used_evolution_model;
            (primary, used_model, Some(plan), files)
        }
    };

    let bundle_files: Vec<String> = staged_file_paths.iter().map(|(p, _, _)| p.clone()).collect();
    let mut worktree_guard = WorktreeCleanupGuard::new(worktree_run_dir.clone());
    write_private_dir(&worktree_bundle_dir)?;
    for (rel_path, bytes, exec_flag) in &staged_file_paths {
        write_private_bytes(&worktree_bundle_dir.join(rel_path), bytes, *exec_flag)?;
    }

    let bundle = Bundle::from_dir(&worktree_bundle_dir).context("failed hashing synthesized worktree bundle")?;
    review_executable_bundle(&bundle).context("synthesized bundle failed deterministic SL11 executable review")?;
    let candidate_revision = bundle.revision_id().clone();

    // Stage 3: Record developer delivery in xin/coord (`running -> pending_qa`).
    let dev_evidence = serde_json::json!({
        "pattern_id": pattern.pattern_id.as_str(),
        "candidate_revision": candidate_revision.to_string(),
        "tool_name": tool_name,
        "script_rel_path": script_rel_path,
    })
    .to_string();
    let delivery = record_dev_delivery(
        config,
        DevDeliveryInput {
            project_id: L3_COORD_PROJECT_ID.to_string(),
            task_id: xin_task_id.clone(),
            run_id: Some(run_id.clone()),
            lease_epoch: claimed_task.lease_epoch,
            dev_actor: L3_DEV_ACTOR.to_string(),
            repo_sha: Some(candidate_revision.to_string()),
            artifact_path: Some(worktree_bundle_dir.display().to_string()),
            self_test_mode: Some("real_runtime".to_string()),
            verdict: None,
            evidence_json: Some(dev_evidence),
            summary: Some(format!(
                "Synthesized SL11 executable bundle {} ({})",
                skill_slug, candidate_revision
            )),
        },
    )
    .context("failed recording xin/coord Stage 3 developer delivery")?;

    let delivered_epoch = match delivery {
        LifecycleReceiptOutcome::Recorded { task, .. } => task.lease_epoch,
        other => bail!("xin/coord Stage 3 delivery did not record pending_qa state: {other:?}"),
    };

    // Stage 4: Independent real-runtime QA execution & `evaluate_qa_gate` submission.
    let (qa_ok, qa_summary, qa_evidence) = run_real_runtime_qa_verification(
        config,
        &worktree_bundle_dir,
        &candidate_revision,
        &script_rel_path,
        extended_plan.as_ref(),
    )
    .await?;
    let verdict_str = if qa_ok { "passed" } else { "failed" };

    let qa_gate_outcome = evaluate_qa_gate(
        config,
        QaEvaluationInput {
            project_id: L3_COORD_PROJECT_ID.to_string(),
            task_id: xin_task_id.clone(),
            run_id: Some(run_id.clone()),
            lease_epoch: Some(delivered_epoch),
            qa_actor: L3_QA_ACTOR.to_string(),
            verification_mode: "real_runtime".to_string(),
            verdict: verdict_str.to_string(),
            artifact_path: Some(worktree_bundle_dir.display().to_string()),
            evidence_json: Some(qa_evidence.to_string()),
            summary: Some(qa_summary.clone()),
        },
    )
    .context("failed evaluating xin/coord Stage 4 QA gate")?;

    let qa_gate_accepted = match qa_gate_outcome {
        LifecycleReceiptOutcome::Recorded { .. } if qa_ok => true,
        LifecycleReceiptOutcome::GateRejected { .. } => false,
        other => {
            bail!("unexpected xin/coord QA gate outcome: {other:?}");
        }
    };

    if !qa_gate_accepted {
        let _ = crate::self_system::evolution::record_negative_result(
            &config.workspace_dir,
            &crate::self_system::evolution::RecordNegativeResultInput {
                domain: crate::self_system::evolution::NegativeDomain::L3Executable,
                subject: format!("{}:{}", pattern.task_family, bundle_kind.as_str()),
                hypothesis: format!("synthesize L3 {} bundle for tool `{tool_name}`", bundle_kind.as_str()),
                outcome_kind: crate::self_system::evolution::NegativeOutcomeKind::QaFailed,
                reason: qa_summary.clone(),
            },
        );
    }

    let mut published = false;
    let mut published_skill_id = None;
    let mut published_generation = None;
    let mut suite_digest = None;
    let mut suite_path = None;

    if qa_gate_accepted && publish_requested && service.mode() == LifecycleMode::Auto {
        let svc = Arc::clone(service);
        let dir_for_import = worktree_bundle_dir.clone();
        let rev_for_import = candidate_revision.clone();
        let imported =
            crate::runtime::blocking::spawn_blocking(move || svc.import_executable(&dir_for_import, &rev_for_import))
                .await
                .context("L3 import_executable worker panicked")??;

        published = true;
        published_skill_id = Some(imported.skill_id.to_string());
        published_generation = Some(imported.generation);

        // Bootstrap and persist deterministic 6-case FrozenSuite for the newly published executable skill.
        let svc_for_suite = Arc::clone(service);
        let skill_for_suite = imported.skill_id.clone();
        match crate::runtime::blocking::spawn_blocking(move || svc_for_suite.bootstrap_skill_suite(&skill_for_suite))
            .await
        {
            Ok(Ok(frozen)) => {
                let dest = config
                    .workspace_dir
                    .join("self")
                    .join("suites")
                    .join(format!("{}.json", imported.skill_id));
                let dest_clone = dest.clone();
                let frozen_clone = frozen.clone();
                match crate::runtime::blocking::spawn_blocking(move || {
                    write_suite_json_private(&dest_clone, &frozen_clone)
                })
                .await
                {
                    Ok(Ok(())) => {
                        suite_digest = Some(frozen.digest().to_owned());
                        suite_path = Some(dest.display().to_string());
                        if let Err(err) =
                            register_and_install_synthesized_suite(config, &imported.skill_id, &frozen).await
                        {
                            tracing::warn!(
                                skill_id = %imported.skill_id,
                                %err,
                                "L3 synthesized suite persisted on disk but config registration deferred"
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(skill_id = %imported.skill_id, %err, "failed writing L3 synthesized FrozenSuite");
                    }
                    Err(err) => {
                        tracing::warn!(skill_id = %imported.skill_id, %err, "L3 FrozenSuite write worker panicked");
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(skill_id = %imported.skill_id, %err, "L3 FrozenSuite bootstrap failed");
            }
            Err(err) => {
                tracing::warn!(skill_id = %imported.skill_id, %err, "L3 FrozenSuite bootstrap worker panicked");
            }
        }
    }

    let outcome = L3SynthesisOutcome {
        pattern_id: pattern.pattern_id.to_string(),
        task_family: pattern.task_family.clone(),
        xin_project_id: L3_COORD_PROJECT_ID.to_string(),
        xin_task_id,
        xin_run_id: run_id,
        worktree_bundle_dir: worktree_bundle_dir.display().to_string(),
        tool_name,
        script_rel_path,
        bundle_kind: bundle_kind.as_str().to_string(),
        bundle_files,
        candidate_revision: candidate_revision.to_string(),
        used_evolution_model,
        qa_passed: qa_gate_accepted,
        qa_verdict: if qa_gate_accepted {
            "passed".to_string()
        } else {
            "failed".to_string()
        },
        qa_summary,
        published,
        published_skill_id,
        published_generation,
        suite_digest,
        suite_path,
        gate_denied: false,
        gate_reason: None,
        synthesized_at,
    };

    if qa_gate_accepted {
        worktree_guard.disarm();
        let receipt_path = l3_receipt_path(&config.workspace_dir, &pattern.pattern_id);
        if let Ok(bytes) = serde_json::to_vec_pretty(&outcome) {
            let _ = write_private_bytes(&receipt_path, &bytes, false);
        }
    }

    Ok(outcome)
}

/// Run one bounded L3 `MissingSkill` executable synthesis cycle for the daemon scheduler or `Tick`.
pub async fn run_l3_missing_skill_synthesis_cycle(
    config: &Config,
    service: &Arc<SkillsLifecycleService>,
    publish_when_auto: bool,
) -> Result<L3SynthesisCycleReport> {
    if !config.skills_lifecycle.enabled
        || !config.skills_lifecycle.allow_executable_proposals
        || service.mode() < LifecycleMode::Shadow
    {
        return Ok(L3SynthesisCycleReport::default());
    }

    let svc = Arc::clone(service);
    let patterns = crate::runtime::blocking::spawn_blocking(move || svc.active_missing_skill_patterns())
        .await
        .context("active_missing_skill_patterns worker failed")??;

    let max_per_cycle = usize::try_from(service.settings().limits.max_proposals_per_cycle.max(1)).unwrap_or(1);
    let mut report = L3SynthesisCycleReport {
        patterns_considered: patterns.len(),
        ..L3SynthesisCycleReport::default()
    };

    for pattern in patterns {
        if report.executables_synthesized >= max_per_cycle {
            break;
        }
        let receipt = l3_receipt_path(&config.workspace_dir, &pattern.pattern_id);
        if receipt.exists() {
            report.skipped_already_synthesized = report.skipped_already_synthesized.saturating_add(1);
            continue;
        }

        let should_publish = publish_when_auto && service.mode() == LifecycleMode::Auto;
        let outcome = synthesize_executable_skill_for_pattern(config, service, &pattern, None, should_publish).await?;

        if outcome.gate_denied {
            report.outcomes.push(outcome);
            break;
        }
        report.executables_synthesized = report.executables_synthesized.saturating_add(1);
        if outcome.qa_passed {
            report.executables_qa_passed = report.executables_qa_passed.saturating_add(1);
        }
        if outcome.published {
            report.executables_published = report.executables_published.saturating_add(1);
        }
        report.outcomes.push(outcome);
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::skills_lifecycle::SkillsLifecycleModeConfig;
    use crate::security::AutonomyLevel;
    use crate::skills::lifecycle::{
        ConsolidationRequest, ExperienceOutcome, PatternScope, TaskTerminal, TerminalObservations, on_task_terminal,
    };
    use crate::xin::store::list_task_receipts;
    use tempfile::TempDir;

    fn build_l3_test_config(tmp: &TempDir, mode: SkillsLifecycleModeConfig, autonomy: AutonomyLevel) -> Config {
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).expect("test: create ws");
        let config_path = tmp.path().join("config.toml");
        fs::write(&config_path, "").expect("test: write empty config.toml");

        let mut cfg = Config {
            workspace_dir: ws,
            config_path,
            ..Config::default()
        };
        cfg.autonomy.level = autonomy;
        cfg.skills_lifecycle.enabled = true;
        cfg.skills_lifecycle.mode = mode;
        cfg.skills_lifecycle.owner_scope = Some("owner-l3-test".to_string());
        cfg.skills_lifecycle.allow_executable_proposals = true;
        cfg
    }

    fn seed_missing_skill_pattern(config: &Config, service: &SkillsLifecycleService) -> KnowledgePattern {
        let owner = service.owner_scope().clone();
        let obs = TerminalObservations::default();
        let mut exp_ids = Vec::new();
        for idx in 0..3 {
            let task_id = format!("uncovered-root-task-{idx}");
            let tr_id = format!("tr-{task_id}");
            let record = on_task_terminal(
                &config.workspace_dir,
                &owner,
                &TaskTerminal {
                    task_id: &task_id,
                    terminal_receipt_id: &tr_id,
                    outcome: ExperienceOutcome::Success,
                    observations: Some(&obs),
                    root_task: true,
                },
            )
            .expect("test: record uncovered terminal")
            .expect("test: uncovered root task recorded");
            exp_ids.push(record.experience.record_id);
        }

        let consolidated = service
            .store
            .consolidate_pattern(&ConsolidationRequest {
                task_family: "parquet-schema-audit".to_string(),
                failure_class: FailureClass::MissingSkill,
                skill_id: None,
                scope: PatternScope {
                    environment: "linux".to_string(),
                    capabilities: vec!["shell".to_string()],
                },
                statement: "Inspect schema drift and emit deterministic JSON diagnostics before batch ingestion."
                    .to_string(),
                applicability: vec!["Batch ingestion pre-flight checks".to_string()],
                exceptions: vec!["Single-row interactive queries".to_string()],
                evidence: exp_ids,
                counterevidence: Vec::new(),
            })
            .expect("test: consolidate MissingSkill pattern");
        consolidated.pattern
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn static_safety_guard_rejects_destructive_tokens_and_accepts_clean_posix_script() {
        let bad_rm = "#!/bin/sh\nset -eu\nif [ \"${1:-}\" = \"--self-test\" ]; then exit 0; fi\nrm -rf /tmp/foo\n";
        let rm_err = validate_synthesized_script_safety(bad_rm).expect_err("test: rm -rf / must be rejected");
        assert!(rm_err.to_string().contains("rm -rf /"));

        let bad_sudo = "#!/bin/sh\nset -eu\nif [ \"${1:-}\" = \"--self-test\" ]; then exit 0; fi\nsudo id\n";
        let err = validate_synthesized_script_safety(bad_sudo).expect_err("test: sudo must be rejected");
        assert!(err.to_string().contains("sudo "));

        let bad_cfg = "#!/bin/sh\nset -eu\n# --self-test\ncat config.toml\n";
        let cfg_err =
            validate_synthesized_script_safety(bad_cfg).expect_err("test: config.toml reference must be rejected");
        assert!(cfg_err.to_string().contains("config.toml"));

        let clean =
            "#!/bin/sh\nset -eu\nif [ \"${1:-}\" = \"--self-test\" ]; then printf '{\"ok\":true}\\n'; exit 0; fi\n";
        validate_synthesized_script_safety(clean).expect("test: clean POSIX script passes");
    }

    #[tokio::test]
    async fn l3_synthesis_supervised_autonomy_is_blocked_by_high_risk_gate() {
        let tmp = TempDir::new().expect("test: tempdir");
        let cfg = build_l3_test_config(&tmp, SkillsLifecycleModeConfig::Auto, AutonomyLevel::Supervised);
        let service = crate::skills::lifecycle_runtime::open_service(&cfg.workspace_dir, &cfg.skills_lifecycle)
            .expect("test: open_service")
            .expect("test: enabled service");
        let pattern = seed_missing_skill_pattern(&cfg, &service);

        let outcome = synthesize_executable_skill_for_pattern(&cfg, &service, &pattern, None, true)
            .await
            .expect("test: gated synthesis returns structured outcome");
        assert!(outcome.gate_denied);
        assert!(!outcome.qa_passed);
        assert!(!outcome.published);
    }

    #[tokio::test]
    async fn l3_synthesis_end_to_end_xin_coord_worktree_qa_gate_publish_and_suite_bootstrap() {
        let tmp = TempDir::new().expect("test: tempdir");
        let cfg = build_l3_test_config(&tmp, SkillsLifecycleModeConfig::Auto, AutonomyLevel::Full);
        let service = crate::skills::lifecycle_runtime::open_service(&cfg.workspace_dir, &cfg.skills_lifecycle)
            .expect("test: open_service")
            .expect("test: enabled service");
        let pattern = seed_missing_skill_pattern(&cfg, &service);

        let outcome =
            synthesize_executable_skill_for_pattern(&cfg, &service, &pattern, Some("parquet-schema-helper"), true)
                .await
                .expect("test: full L3 synthesis + QA gate + import_executable");

        assert!(!outcome.gate_denied);
        assert!(outcome.qa_passed, "QA summary: {}", outcome.qa_summary);
        assert_eq!(outcome.qa_verdict, "passed");
        assert!(outcome.published);
        let published_skill = outcome.published_skill_id.as_deref().expect("test: published skill id");
        assert!(published_skill.starts_with("parquet-schema-helper-"));
        assert_eq!(outcome.published_generation, Some(1));
        assert!(outcome.suite_digest.as_deref().is_some_and(|d| d.len() == 64));

        // Verify xin/coord recorded both Stage 3 `delivered` and Stage 4 `accepted` receipts
        // with independent actors (`rsi-l3-synthesizer` vs `rsi-l3-qa-verifier`).
        let receipts =
            list_task_receipts(&cfg, &outcome.xin_project_id, &outcome.xin_task_id).expect("test: list xin receipts");
        assert!(
            receipts.iter().any(|r| {
                r.stage == "delivered" && r.actor.as_deref() == Some(L3_DEV_ACTOR) && r.run_id == outcome.xin_run_id
            }),
            "expected Stage 3 dev delivery receipt: {receipts:?}"
        );
        assert!(
            receipts.iter().any(|r| {
                r.stage == "accepted"
                    && r.actor.as_deref() == Some(L3_QA_ACTOR)
                    && r.verification_mode.as_deref() == Some("real_runtime")
                    && r.run_id == outcome.xin_run_id
            }),
            "expected Stage 4 real_runtime QA acceptance receipt: {receipts:?}"
        );
    }

    #[test]
    fn worktree_cleanup_guard_deletes_armed_dir_and_preserves_disarmed_dir() {
        let tmp = TempDir::new().expect("test: tempdir");
        let leaked = tmp.path().join("armed-run");
        fs::create_dir_all(leaked.join("bundle")).expect("test: create armed dir");
        {
            let _guard = WorktreeCleanupGuard::new(leaked.clone());
            assert!(leaked.exists());
        }
        assert!(!leaked.exists(), "armed guard must remove worktree dir on drop");

        let accepted = tmp.path().join("disarmed-run");
        fs::create_dir_all(accepted.join("bundle")).expect("test: create disarmed dir");
        {
            let mut guard = WorktreeCleanupGuard::new(accepted.clone());
            guard.disarm();
        }
        assert!(accepted.exists(), "disarmed guard must preserve accepted worktree dir");
    }

    #[tokio::test]
    async fn l3_synthesis_multifile_and_mcp_bundles_pass_sl11_and_real_runtime_qa() {
        let tmp = TempDir::new().expect("test: tempdir");
        let cfg = build_l3_test_config(&tmp, SkillsLifecycleModeConfig::Auto, AutonomyLevel::Full);
        let service = crate::skills::lifecycle_runtime::open_service(&cfg.workspace_dir, &cfg.skills_lifecycle)
            .expect("test: open_service")
            .expect("test: enabled service");
        let pattern = seed_missing_skill_pattern(&cfg, &service);

        let mf = synthesize_executable_skill_with_kind(
            &cfg,
            &service,
            &pattern,
            Some("parquet-multi-helper"),
            L3BundleKind::MultiFile,
            true,
        )
        .await
        .expect("test: multi-file L3 synthesis");
        assert!(mf.qa_passed, "multi-file QA failed: {}", mf.qa_summary);
        assert!(mf.published);
        assert_eq!(mf.bundle_kind, "multi-file");
        assert!(mf.bundle_files.iter().any(|p| p == "scripts/lib/common.sh"));
        assert!(mf.bundle_files.iter().any(|p| p == "references/schema.json"));

        let mcp = synthesize_executable_skill_with_kind(
            &cfg,
            &service,
            &pattern,
            Some("parquet-mcp-server"),
            L3BundleKind::Mcp,
            true,
        )
        .await
        .expect("test: MCP stdio L3 synthesis");
        assert!(mcp.qa_passed, "MCP QA failed: {}", mcp.qa_summary);
        assert!(mcp.published);
        assert_eq!(mcp.bundle_kind, "mcp");
        assert!(mcp.bundle_files.iter().any(|p| p == "mcp/server.py"));
        assert!(mcp.bundle_files.iter().any(|p| p == "mcp/manifest.json"));
    }

    #[test]
    fn mcp_python_safety_guard_rejects_subprocess_and_network() {
        use crate::skills::lifecycle::l3_bundles::validate_synthesized_python_safety;
        let bad = "import subprocess\n# \"jsonrpc\" \"tools/list\" \"tools/call\"\nsubprocess.run(['id'])\n";
        assert!(validate_synthesized_python_safety(bad).is_err());
        let bad_net = "import socket\n# \"jsonrpc\" \"tools/list\" \"tools/call\"\n";
        assert!(validate_synthesized_python_safety(bad_net).is_err());
    }
}
