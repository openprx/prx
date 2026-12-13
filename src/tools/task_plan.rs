//! Persistent autonomous task decomposition & working-state checkpoint tool (`task_plan`).
//!
//! Enables PRX to break complex multi-step coding, analysis, and long-running tasks into
//! ordered verifiable steps persisted atomically under `<workspace>/self/plans/active_plan.json`.
//! The active plan survives context compaction and is re-injected into the runtime prompt
//! and used by the turn engine's anti-premature-stop continuation guard.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::security::SecurityPolicy;

const TOOL_NAME: &str = "task_plan";
const PLAN_SCHEMA_VERSION: u32 = 1;
const MAX_PLAN_STEPS: usize = 32;
const MAX_DEPENDS_PER_STEP: usize = 16;
const MAX_TEXT_CHARS: usize = 400;
const DEFAULT_PARALLEL_WORKERS: usize = 4;
const MAX_PARALLEL_WORKERS: usize = 8;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Lifecycle state of an individual step in [`ActiveTaskPlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
    Skipped,
}

impl PlanStepStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Skipped => "skipped",
        }
    }

    #[must_use]
    pub const fn is_unfinished(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress)
    }
}

/// One decomposed executable/verifiable step inside [`ActiveTaskPlan`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub status: PlanStepStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Persisted autonomous working-state plan (`<workspace>/self/plans/active_plan.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTaskPlan {
    pub schema_version: u32,
    pub goal: String,
    pub steps: Vec<PlanStep>,
    #[serde(default)]
    pub touched_files: Vec<String>,
    #[serde(default)]
    pub open_risks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verification: Option<String>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xin_goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub xin_step_map: BTreeMap<String, String>,
}

/// Compact summary consumed by the turn engine's anti-premature-stop guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnfinishedPlanSummary {
    pub goal: String,
    pub done_count: usize,
    pub total_count: usize,
    pub remaining_count: usize,
    pub has_blocked: bool,
    pub next_step_id: String,
    pub next_step_title: String,
}

/// Canonical path to the active autonomous plan file inside `workspace_dir`.
#[must_use]
pub fn active_plan_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("plans").join("active_plan.json")
}

/// Sanitize an optional named plan identifier (`plan_id`) to a safe filename slug.
///
/// `None`, empty strings, or `"active"` resolve to `active_plan.json` (the default
/// workspace plan). Named plans resolve to `plan_<slug>.json` so parallel subagents
/// or concurrent sessions can maintain isolated plans without clobbering each other.
fn resolve_plan_path(workspace_dir: &Path, plan_id: Option<&str>) -> Result<(String, PathBuf)> {
    let raw = plan_id.map(str::trim).unwrap_or("");
    if raw.is_empty() || raw.eq_ignore_ascii_case("active") {
        return Ok(("active".to_owned(), active_plan_path(workspace_dir)));
    }
    if raw.len() > 48 || !raw.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        bail!("invalid plan_id `{raw}`; use 1..=48 ASCII letters, digits, '-' or '_'");
    }
    let slug = raw.to_ascii_lowercase();
    let path = workspace_dir
        .join("self")
        .join("plans")
        .join(format!("plan_{slug}.json"));
    Ok((slug, path))
}

/// Load a plan from `path`, returning `Ok(None)` when absent.
fn load_plan_at(path: &Path) -> Result<Option<ActiveTaskPlan>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).with_context(|| format!("failed reading task plan {}", path.display()))?;
    let plan: ActiveTaskPlan =
        serde_json::from_str(&raw).with_context(|| format!("failed parsing task plan {}", path.display()))?;
    Ok(Some(plan))
}

/// Load the workspace's active task plan, returning `Ok(None)` when none is present.
pub fn load_active_plan(workspace_dir: &Path) -> Result<Option<ActiveTaskPlan>> {
    load_plan_at(&active_plan_path(workspace_dir))
}

/// Return unfinished step summary when an active plan still has `pending` or `in_progress` work.
#[must_use]
pub fn active_plan_unfinished_summary(workspace_dir: &Path) -> Option<UnfinishedPlanSummary> {
    let plan = load_active_plan(workspace_dir).ok().flatten()?;
    let total_count = plan.steps.len();
    let done_count = plan
        .steps
        .iter()
        .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
        .count();
    let has_blocked = plan.steps.iter().any(|s| s.status == PlanStepStatus::Blocked);
    let remaining: Vec<&PlanStep> = plan.steps.iter().filter(|s| s.status.is_unfinished()).collect();
    let ready = ready_steps(&plan);
    let next = ready
        .iter()
        .find(|s| s.status == PlanStepStatus::InProgress)
        .or_else(|| ready.first())
        .or_else(|| remaining.iter().find(|s| s.status == PlanStepStatus::InProgress))
        .or_else(|| remaining.first())?;

    let remaining_count = remaining.len();
    let next_step_id = next.id.clone();
    let next_step_title = next.title.clone();

    Some(UnfinishedPlanSummary {
        goal: plan.goal,
        done_count,
        total_count,
        remaining_count,
        has_blocked,
        next_step_id,
        next_step_title,
    })
}

/// Render a bounded Markdown checkpoint of the active plan for prompt/compaction injection.
///
/// Returns `Ok(None)` when no active plan has unfinished steps so idle workspaces keep
/// byte-identical prompts.
pub fn render_active_plan_checkpoint(workspace_dir: &Path, max_chars: usize) -> Result<Option<String>> {
    let Some(plan) = load_active_plan(workspace_dir)? else {
        return Ok(None);
    };
    let has_unfinished = plan.steps.iter().any(|s| s.status.is_unfinished());
    if !has_unfinished {
        return Ok(None);
    }

    let done = plan
        .steps
        .iter()
        .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
        .count();
    let mut out = format!(
        "## Active Autonomous Task Plan ({done}/{} completed)\n\nGoal: {}\n",
        plan.steps.len(),
        plan.goal
    );
    for step in &plan.steps {
        let mut line = format!("- [{}] {}: {}", step.status.as_str(), step.id, step.title);
        if let Some(ver) = &step.verification {
            line.push_str(&format!(" (verify: {ver})"));
        }
        if let Some(cmd) = &step.verify_cmd {
            line.push_str(&format!(" [cmd: `{cmd}`]"));
        }
        if let Some(notes) = &step.notes {
            line.push_str(&format!(" — {notes}"));
        }
        line.push('\n');
        if out.chars().count().saturating_add(line.chars().count()) > max_chars.max(512) {
            break;
        }
        out.push_str(&line);
    }
    if !plan.touched_files.is_empty() {
        let files_line = format!("\nTouched files: {}\n", plan.touched_files.join(", "));
        if out.chars().count().saturating_add(files_line.chars().count()) <= max_chars.max(512) {
            out.push_str(&files_line);
        }
    }
    if let Some(last_ver) = &plan.last_verification {
        let ver_line = format!("Last verification: {last_ver}\n");
        if out.chars().count().saturating_add(ver_line.chars().count()) <= max_chars.max(512) {
            out.push_str(&ver_line);
        }
    }
    Ok(Some(out))
}

fn save_plan_at(path: &Path, plan: &ActiveTaskPlan) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("failed creating {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                .with_context(|| format!("failed setting 0700 on {}", parent.display()))?;
        }
    }
    let bytes = serde_json::to_vec_pretty(plan).context("failed serializing task plan")?;
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp).with_context(|| format!("failed creating {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp.display()))?;
    }
    file.write_all(&bytes)
        .with_context(|| format!("failed writing {}", tmp.display()))?;
    file.write_all(b"\n")
        .with_context(|| format!("failed finishing {}", tmp.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("failed replacing {}", path.display()))
}

fn clear_plan_at(path: &Path) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(path).with_context(|| format!("failed removing {}", path.display()))?;
    Ok(true)
}

fn list_plans(workspace_dir: &Path) -> Result<Vec<Value>> {
    let dir = workspace_dir.join("self").join("plans");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    entries.sort();
    let mut out = Vec::new();
    for path in entries {
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let plan_id = if fname == "active_plan.json" {
            "active".to_owned()
        } else if let Some(rest) = fname.strip_prefix("plan_").and_then(|s| s.strip_suffix(".json")) {
            rest.to_owned()
        } else {
            continue;
        };
        if let Ok(Some(plan)) = load_plan_at(&path) {
            let done = plan
                .steps
                .iter()
                .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
                .count();
            let remaining = plan.steps.iter().filter(|s| s.status.is_unfinished()).count();
            out.push(json!({
                "plan_id": plan_id,
                "goal": plan.goal,
                "done": done,
                "total": plan.steps.len(),
                "remaining": remaining,
                "updated_at": plan.updated_at,
            }));
        }
    }
    Ok(out)
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

/// Return unfinished steps whose `depends_on` prerequisites are all `done` or `skipped`.
fn ready_steps(plan: &ActiveTaskPlan) -> Vec<&PlanStep> {
    let completed: std::collections::HashSet<&str> = plan
        .steps
        .iter()
        .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
        .map(|s| s.id.as_str())
        .collect();
    plan.steps
        .iter()
        .filter(|s| s.status.is_unfinished() && s.depends_on.iter().all(|dep| completed.contains(dep.as_str())))
        .collect()
}

/// Validate step IDs and `depends_on` DAG invariants (unique IDs, known targets, no cycles).
fn validate_step_dag(steps: &[PlanStep]) -> Result<()> {
    let mut ids = std::collections::HashSet::with_capacity(steps.len());
    for step in steps {
        if !ids.insert(step.id.as_str()) {
            bail!("duplicate step id `{}`", step.id);
        }
    }
    let mut adj: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::with_capacity(steps.len());
    for step in steps {
        let mut deps = Vec::with_capacity(step.depends_on.len());
        for dep in &step.depends_on {
            if dep == &step.id {
                bail!("step `{}` cannot depend on itself", step.id);
            }
            if !ids.contains(dep.as_str()) {
                bail!("step `{}` depends on unknown step `{dep}`", step.id);
            }
            deps.push(dep.as_str());
        }
        adj.insert(step.id.as_str(), deps);
    }
    // 3-color DFS cycle detection: 0=unvisited, 1=visiting, 2=done.
    let mut color: std::collections::HashMap<&str, u8> = std::collections::HashMap::with_capacity(steps.len());
    for step in steps {
        if color.get(step.id.as_str()).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, bool)> = vec![(step.id.as_str(), false)];
        while let Some((node, expanded)) = stack.pop() {
            if expanded {
                color.insert(node, 2);
                continue;
            }
            match color.get(node).copied().unwrap_or(0) {
                2 => continue,
                1 => bail!("cyclic depends_on detected involving step `{node}`"),
                _ => {
                    color.insert(node, 1);
                    stack.push((node, true));
                    if let Some(deps) = adj.get(node) {
                        for &dep in deps {
                            let c = color.get(dep).copied().unwrap_or(0);
                            if c == 1 {
                                bail!("cyclic depends_on detected involving step `{dep}`");
                            }
                            if c == 0 {
                                stack.push((dep, false));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Validate and preserve a `verify_cmd` command string without collapsing
/// internal whitespace or significant newlines.
///
/// Only the exact empty string `""` maps to `Ok(None)` (explicit clear).
/// Rejects disallowed control characters on the raw input *before* trimming so
/// leading/trailing CR/VT/FF/NUL are never silently stripped (R17-PLAN-N1),
/// and rejects non-empty whitespace-only strings such as `"\t\n"` or `"   "`
/// so they never silently erase an existing command (R18-PLAN-N1).
fn validate_verify_cmd(raw: &str) -> Result<Option<String>> {
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
        bail!("verify_cmd contains unsupported control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("verify_cmd must not be whitespace-only; pass an empty string \"\" to clear it");
    }
    if trimmed.chars().count() > MAX_TEXT_CHARS {
        bail!("verify_cmd exceeds maximum length of {MAX_TEXT_CHARS} characters");
    }
    Ok(Some(trimmed.to_owned()))
}

/// Parse a step's `depends_on` list without silent truncation (R18-DAG-N2).
///
/// Rejects lists exceeding [`MAX_DEPENDS_PER_STEP`] entries so trailing
/// prerequisites (whether unknown or unfinished) are never silently dropped.
fn parse_depends_on(step_id: &str, val: Option<&Value>) -> Result<Vec<String>> {
    let Some(raw) = val else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = raw.as_array() else {
        bail!("step `{step_id}` depends_on must be an array of step ids");
    };
    if arr.len() > MAX_DEPENDS_PER_STEP {
        bail!(
            "step `{step_id}` declares {} depends_on entries (maximum is {MAX_DEPENDS_PER_STEP})",
            arr.len()
        );
    }
    let mut deps = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(dep_raw) = item.as_str() else {
            bail!("step `{step_id}` depends_on entries must be strings");
        };
        let sanitized = sanitize_text(dep_raw, 200);
        if !sanitized.is_empty() {
            deps.push(sanitized);
        }
    }
    Ok(deps)
}

fn worker_plan_slug(step_id: &str) -> String {
    let mut suffix = String::new();
    for ch in step_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            suffix.push(ch.to_ascii_lowercase());
        } else {
            suffix.push('-');
        }
        if suffix.len() >= 40 {
            break;
        }
    }
    let trimmed = suffix.trim_matches('-');
    if trimmed.is_empty() {
        "worker-step".to_owned()
    } else {
        format!("worker-{trimmed}")
    }
}

fn build_parallel_worker_prompt(plan_id: &str, goal: &str, step: &PlanStep) -> String {
    let worker_plan_id = worker_plan_slug(&step.id);
    let mut lines = vec![
        format!("Execute step `{}` of plan `{plan_id}`.", step.id),
        format!("Goal: {goal}"),
        format!("Step {}: {}", step.id, step.title),
    ];
    if let Some(verification) = &step.verification {
        lines.push(format!("Verification criteria: {verification}"));
    }
    if let Some(verify_cmd) = &step.verify_cmd {
        lines.push(format!("Verification command:\n{verify_cmd}"));
    }
    if let Some(notes) = &step.notes {
        lines.push(format!("Context notes: {notes}"));
    }
    lines.push(format!(
        "Track progress with task_plan(plan_id=\"{worker_plan_id}\") so you do not overwrite the parent plan, run the verification check, and report concrete evidence when done."
    ));
    lines.join("\n")
}

fn parse_status(raw: &str) -> Result<PlanStepStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pending" => Ok(PlanStepStatus::Pending),
        "in_progress" | "in-progress" => Ok(PlanStepStatus::InProgress),
        "done" | "completed" => Ok(PlanStepStatus::Done),
        "blocked" => Ok(PlanStepStatus::Blocked),
        "skipped" => Ok(PlanStepStatus::Skipped),
        other => bail!("invalid step status `{other}`; expected pending|in_progress|done|blocked|skipped"),
    }
}

fn parse_string_list(val: Option<&Value>, cap: usize) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| sanitize_text(s, 200))
                .filter(|s| !s.is_empty())
                .take(cap)
                .collect()
        })
        .unwrap_or_default()
}

/// First-class autonomous task decomposition & checkpoint tool.
pub struct TaskPlanTool {
    policy: Arc<SecurityPolicy>,
    /// Optional default plan identifier used when `args["plan_id"]` is omitted.
    /// Spawned workers set this to an isolated worker slug so they never clobber
    /// the parent session's `active_plan.json`.
    default_plan_id: Option<String>,
}

impl TaskPlanTool {
    #[must_use]
    pub const fn new(policy: Arc<SecurityPolicy>) -> Self {
        Self {
            policy,
            default_plan_id: None,
        }
    }

    #[must_use]
    pub fn with_default_plan_id(mut self, plan_id: Option<String>) -> Self {
        self.default_plan_id = plan_id;
        self
    }

    fn workspace_dir(&self) -> PathBuf {
        self.policy.workspace_dir.clone()
    }
}

#[async_trait]
impl Tool for TaskPlanTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Manage persistent autonomous task decomposition plans (set, update, get, next, clear, list, promote_to_xin, sync_from_xin, parallel_batch) with optional plan_id isolation, durable xin Goal/Step promotion, and parallel DAG batch fan-out."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["set", "update", "get", "next", "clear", "list", "promote_to_xin", "sync_from_xin", "parallel_batch"],
                    "description": "Operation: 'set' creates/replaces plan, 'update' updates one step, 'get' inspects plan, 'next' returns ready dependency-satisfied steps, 'clear' removes finished plan, 'list' lists all saved plans, 'promote_to_xin' persists plan DAG into durable xin SQLite store, 'sync_from_xin' pulls live xin step statuses into plan, 'parallel_batch' builds ready-step fan-out arguments for sessions_spawn"
                },
                "plan_id": {
                    "type": "string",
                    "description": "Optional plan slug (default: 'active' -> active_plan.json; named slug creates an isolated plan for concurrent workers/sessions)"
                },
                "max_workers": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 8,
                    "description": "Optional maximum parallel worker tasks for action='parallel_batch' (default: 4, range: 1..=8; out-of-range values are rejected by schema)"
                },
                "auto_run": {
                    "type": "boolean",
                    "default": false,
                    "description": "Optional flag for action='promote_to_xin' (default: false). When false, persists the DAG in xin as a paused durable checkpoint so background xin workers do not race foreground sessions_spawn; set true only to hand off immediately to unattended background xin execution."
                },
                "goal": {
                    "type": "string",
                    "description": "Overall task goal (required for action='set')"
                },
                "steps": {
                    "type": "array",
                    "description": "Ordered list of verifiable steps (required for action='set')",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Short unique step id such as 's1'" },
                            "title": { "type": "string", "description": "Concise imperative step title" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "done", "blocked", "skipped"]
                            },
                            "verification": { "type": "string", "description": "Concrete check or expected outcome proving this step done" },
                            "verify_cmd": { "type": "string", "description": "Optional verification command (e.g. 'cargo test --lib foo')" },
                            "depends_on": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional list of prerequisite step ids that must finish before this step becomes ready"
                            },
                            "notes": { "type": "string", "description": "Optional progress or root-cause notes" }
                        },
                        "required": ["id", "title"]
                    }
                },
                "step_id": {
                    "type": "string",
                    "description": "Target step id (required for action='update')"
                },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "done", "blocked", "skipped"],
                    "description": "New status for step_id (for action='update')"
                },
                "notes": {
                    "type": "string",
                    "description": "Updated progress or verification notes for step_id"
                },
                "touched_files": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of modified files to track across compactions"
                },
                "open_risks": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of unresolved risks or blockers"
                },
                "last_verification": {
                    "type": "string",
                    "description": "Summary of the most recent build/test verification result"
                }
            },
            "required": ["action"]
        })
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(
                    "Missing 'action' parameter (set|update|get|next|clear|list|promote_to_xin|sync_from_xin|parallel_batch)"
                        .into(),
                ),
            });
        };

        let ws = self.workspace_dir();
        if action == "list" {
            let plans = list_plans(&ws)?;
            return Ok(ToolResult {
                success: true,
                output: serde_json::to_string_pretty(&json!({ "plans": plans }))?,
                error: None,
            });
        }

        let requested_plan_id = args
            .get("plan_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.default_plan_id.as_deref());
        let (plan_id, plan_path) = match resolve_plan_path(&ws, requested_plan_id) {
            Ok(resolved) => resolved,
            Err(err) => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(err.to_string()),
                });
            }
        };

        match action {
            "get" => match load_plan_at(&plan_path) {
                Ok(Some(plan)) => Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&plan)?,
                    error: None,
                }),
                Ok(None) => Ok(ToolResult {
                    success: true,
                    output: format!("No task plan found for plan_id='{plan_id}'."),
                    error: None,
                }),
                Err(err) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(err.to_string()),
                }),
            },
            "next" => match load_plan_at(&plan_path) {
                Ok(Some(plan)) => {
                    let ready = ready_steps(&plan);
                    let done = plan
                        .steps
                        .iter()
                        .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
                        .count();
                    let remaining = plan.steps.iter().filter(|s| s.status.is_unfinished()).count();
                    let next_step = ready
                        .iter()
                        .find(|s| s.status == PlanStepStatus::InProgress)
                        .or_else(|| ready.first())
                        .copied();
                    Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "plan_id": plan_id,
                            "goal": plan.goal,
                            "done": done,
                            "total": plan.steps.len(),
                            "remaining": remaining,
                            "next_step": next_step,
                            "ready_step_ids": ready.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                        }))?,
                        error: None,
                    })
                }
                Ok(None) => Ok(ToolResult {
                    success: true,
                    output: format!("No task plan found for plan_id='{plan_id}'."),
                    error: None,
                }),
                Err(err) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(err.to_string()),
                }),
            },
            "clear" => match clear_plan_at(&plan_path) {
                Ok(removed) => Ok(ToolResult {
                    success: true,
                    output: if removed {
                        format!("Task plan '{plan_id}' cleared.")
                    } else {
                        format!("No task plan '{plan_id}' to clear.")
                    },
                    error: None,
                }),
                Err(err) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(err.to_string()),
                }),
            },
            "set" => {
                let goal = args
                    .get("goal")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                    .unwrap_or_default();
                if goal.is_empty() {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("action='set' requires non-empty 'goal'".into()),
                    });
                }
                let Some(raw_steps) = args.get("steps").and_then(Value::as_array) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("action='set' requires non-empty 'steps' array".into()),
                    });
                };
                if raw_steps.is_empty() {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("'steps' array must contain at least one step".into()),
                    });
                }
                if raw_steps.len() > MAX_PLAN_STEPS {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!(
                            "plan declares {} steps (maximum is {MAX_PLAN_STEPS})",
                            raw_steps.len()
                        )),
                    });
                }
                let mut steps = Vec::with_capacity(raw_steps.len());
                for (idx, item) in raw_steps.iter().enumerate() {
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, 32))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("s{}", idx.saturating_add(1)));
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                        .unwrap_or_default();
                    if title.is_empty() {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("step `{id}` is missing non-empty 'title'")),
                        });
                    }
                    let status = match item.get("status").and_then(Value::as_str) {
                        Some(raw_st) => match parse_status(raw_st) {
                            Ok(parsed) => parsed,
                            Err(err) => {
                                return Ok(ToolResult {
                                    success: false,
                                    output: String::new(),
                                    error: Some(err.to_string()),
                                });
                            }
                        },
                        None => PlanStepStatus::Pending,
                    };
                    let verification = item
                        .get("verification")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                        .filter(|s| !s.is_empty());
                    let verify_cmd = match item.get("verify_cmd").and_then(Value::as_str) {
                        Some(raw_cmd) => match validate_verify_cmd(raw_cmd) {
                            Ok(valid) => valid,
                            Err(err) => {
                                return Ok(ToolResult {
                                    success: false,
                                    output: String::new(),
                                    error: Some(err.to_string()),
                                });
                            }
                        },
                        None => None,
                    };
                    let depends_on = match parse_depends_on(&id, item.get("depends_on")) {
                        Ok(deps) => deps,
                        Err(err) => {
                            return Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(err.to_string()),
                            });
                        }
                    };
                    let notes = item
                        .get("notes")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                        .filter(|s| !s.is_empty());
                    steps.push(PlanStep {
                        id,
                        title,
                        status,
                        depends_on,
                        verification,
                        verify_cmd,
                        notes,
                    });
                }
                if let Err(err) = validate_step_dag(&steps) {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err.to_string()),
                    });
                }
                let plan = ActiveTaskPlan {
                    schema_version: PLAN_SCHEMA_VERSION,
                    goal,
                    steps,
                    touched_files: parse_string_list(args.get("touched_files"), 64),
                    open_risks: parse_string_list(args.get("open_risks"), 16),
                    last_verification: args
                        .get("last_verification")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                        .filter(|s| !s.is_empty()),
                    updated_at: Utc::now(),
                    xin_goal_id: None,
                    xin_step_map: BTreeMap::new(),
                };
                save_plan_at(&plan_path, &plan)?;
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&plan)?,
                    error: None,
                })
            }
            "update" => {
                let Some(mut plan) = load_plan_at(&plan_path)? else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("No task plan '{plan_id}'; call action='set' first")),
                    });
                };
                let Some(step_id) = args.get("step_id").and_then(Value::as_str).map(str::trim) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("action='update' requires 'step_id'".into()),
                    });
                };
                let Some(step) = plan.steps.iter_mut().find(|s| s.id == step_id) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("step `{step_id}` not found in active plan")),
                    });
                };
                if let Some(raw_st) = args.get("status").and_then(Value::as_str) {
                    match parse_status(raw_st) {
                        Ok(parsed) => step.status = parsed,
                        Err(err) => {
                            return Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(err.to_string()),
                            });
                        }
                    }
                }
                if let Some(raw_cmd) = args.get("verify_cmd").and_then(Value::as_str) {
                    match validate_verify_cmd(raw_cmd) {
                        Ok(valid) => step.verify_cmd = valid,
                        Err(err) => {
                            return Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(err.to_string()),
                            });
                        }
                    }
                }
                if let Some(notes) = args
                    .get("notes")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                    .filter(|s| !s.is_empty())
                {
                    step.notes = Some(notes);
                }
                for file in parse_string_list(args.get("touched_files"), 64) {
                    if !plan.touched_files.contains(&file) && plan.touched_files.len() < 64 {
                        plan.touched_files.push(file);
                    }
                }
                if args.get("open_risks").is_some() {
                    plan.open_risks = parse_string_list(args.get("open_risks"), 16);
                }
                if let Some(ver) = args
                    .get("last_verification")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_text(s, MAX_TEXT_CHARS))
                    .filter(|s| !s.is_empty())
                {
                    plan.last_verification = Some(ver);
                }
                plan.updated_at = Utc::now();
                save_plan_at(&plan_path, &plan)?;
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&plan)?,
                    error: None,
                })
            }
            "promote_to_xin" => {
                let Some(mut plan) = load_plan_at(&plan_path)? else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("No task plan '{plan_id}'; call action='set' first")),
                    });
                };
                let auto_run = match args.get("auto_run") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("'auto_run' must be a boolean".to_owned()),
                        });
                    }
                };
                match crate::xin::plan_bridge::promote_plan_to_xin_with_mode(&ws, &plan_id, &plan, auto_run) {
                    Ok(report) => {
                        plan.xin_goal_id = Some(report.goal_id.clone());
                        plan.xin_step_map = report.step_id_map.clone();
                        plan.updated_at = Utc::now();
                        save_plan_at(&plan_path, &plan)?;
                        Ok(ToolResult {
                            success: true,
                            output: serde_json::to_string_pretty(&json!({
                                "plan_id": plan_id,
                                "goal_id": report.goal_id,
                                "created_new_goal": report.created_new_goal,
                                "created_steps": report.created_steps,
                                "auto_run": report.auto_run,
                                "step_id_map": report.step_id_map,
                            }))?,
                            error: None,
                        })
                    }
                    Err(err) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err.to_string()),
                    }),
                }
            }
            "sync_from_xin" => {
                let Some(mut plan) = load_plan_at(&plan_path)? else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("No task plan '{plan_id}'; call action='set' first")),
                    });
                };
                match crate::xin::plan_bridge::sync_plan_from_xin(&ws, &mut plan) {
                    Ok(report) => {
                        save_plan_at(&plan_path, &plan)?;
                        let ready_step_ids: Vec<&str> = ready_steps(&plan).iter().map(|s| s.id.as_str()).collect();
                        Ok(ToolResult {
                            success: true,
                            output: serde_json::to_string_pretty(&json!({
                                "plan_id": plan_id,
                                "goal": plan.goal,
                                "goal_id": report.goal_id,
                                "updated_steps": report.updated_steps,
                                "done": report.done,
                                "total": report.total,
                                "remaining": report.remaining,
                                "ready_step_ids": ready_step_ids,
                                "steps": plan.steps,
                            }))?,
                            error: None,
                        })
                    }
                    Err(err) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(err.to_string()),
                    }),
                }
            }
            "parallel_batch" => {
                let Some(plan) = load_plan_at(&plan_path)? else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("No task plan '{plan_id}'; call action='set' first")),
                    });
                };
                let max_workers = args
                    .get("max_workers")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(DEFAULT_PARALLEL_WORKERS)
                    .clamp(1, MAX_PARALLEL_WORKERS);
                let ready = ready_steps(&plan);
                let selected: Vec<&PlanStep> = ready.iter().copied().take(max_workers).collect();
                let tasks: Vec<Value> = selected
                    .iter()
                    .map(|step| json!({ "task": build_parallel_worker_prompt(&plan_id, &plan.goal, step) }))
                    .collect();
                Ok(ToolResult {
                    success: true,
                    output: serde_json::to_string_pretty(&json!({
                        "plan_id": plan_id,
                        "goal": plan.goal,
                        "ready_count": ready.len(),
                        "selected_count": selected.len(),
                        "max_workers": max_workers,
                        "ready_step_ids": ready.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                        "selected_step_ids": selected.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
                        "recommended_tool": "sessions_spawn",
                        "spawn_batch_arguments": {
                            "action": "spawn_batch",
                            "mode": "process",
                            "tasks": tasks,
                        },
                    }))?,
                    error: None,
                })
            }
            other => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!(
                    "unknown action `{other}`; expected set|update|get|next|clear|list|promote_to_xin|sync_from_xin|parallel_batch"
                )),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn task_plan_persists_steps_renders_checkpoint_and_tracks_unfinished_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        assert!(
            render_active_plan_checkpoint(dir.path(), 2048)
                .expect("empty")
                .is_none()
        );
        assert!(active_plan_unfinished_summary(dir.path()).is_none());

        let set_res = tool
            .execute(json!({
                "action": "set",
                "goal": "Refactor parser and pass unit tests",
                "steps": [
                    {"id": "s1", "title": "Locate parser call sites", "status": "in_progress", "verification": "code_search"},
                    {"id": "s2", "title": "Apply edit and run cargo test", "status": "pending", "verification": "cargo test"}
                ]
            }))
            .await
            .expect("set");
        assert!(set_res.success);

        let checkpoint = render_active_plan_checkpoint(dir.path(), 2048)
            .expect("render")
            .expect("active checkpoint");
        assert!(checkpoint.contains("0/2 completed"));
        assert!(checkpoint.contains("Locate parser call sites"));

        let summary = active_plan_unfinished_summary(dir.path()).expect("unfinished");
        assert_eq!(summary.remaining_count, 2);
        assert_eq!(summary.next_step_id, "s1");
        assert!(!summary.has_blocked);

        let upd1 = tool
            .execute(json!({
                "action": "update",
                "step_id": "s1",
                "status": "done",
                "touched_files": ["src/parser.rs"],
                "last_verification": "code_search found 3 call sites"
            }))
            .await
            .expect("update s1");
        assert!(upd1.success);

        let summary2 = active_plan_unfinished_summary(dir.path()).expect("unfinished 2");
        assert_eq!(summary2.remaining_count, 1);
        assert_eq!(summary2.next_step_id, "s2");

        let upd2 = tool
            .execute(json!({"action": "update", "step_id": "s2", "status": "done"}))
            .await
            .expect("update s2");
        assert!(upd2.success);
        assert!(active_plan_unfinished_summary(dir.path()).is_none());
        assert!(render_active_plan_checkpoint(dir.path(), 2048).expect("done").is_none());
    }

    #[tokio::test]
    async fn task_plan_supports_named_plan_isolation_verify_cmd_and_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sec = Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(sec);

        let r1 = tool
            .execute(json!({
                "action": "set",
                "goal": "Main lane goal",
                "steps": [{"id": "s1", "title": "Build core", "verify_cmd": "cargo check"}]
            }))
            .await
            .expect("set active");
        assert!(r1.success);

        let r2 = tool
            .execute(json!({
                "action": "set",
                "plan_id": "worker-a",
                "goal": "Subagent A goal",
                "steps": [{"id": "a1", "title": "Fix module A", "status": "done"}]
            }))
            .await
            .expect("set worker-a");
        assert!(r2.success);

        let list = tool.execute(json!({"action": "list"})).await.expect("list");
        assert!(list.success);
        assert!(list.output.contains("\"plan_id\": \"active\""));
        assert!(list.output.contains("\"plan_id\": \"worker-a\""));

        let chk = render_active_plan_checkpoint(dir.path(), 2048)
            .expect("chk")
            .expect("some");
        assert!(chk.contains("[cmd: `cargo check`]"));

        let bad = tool
            .execute(json!({"action": "get", "plan_id": "../escape"}))
            .await
            .expect("bad");
        assert!(!bad.success);

        // R16-PLAN-N3: verify_cmd must preserve internal whitespace & newlines verbatim.
        let exact_cmd = "printf 'a   b\\n' | grep 'a   b'\necho   multi   space";
        let set_ws = tool
            .execute(json!({
                "action": "set",
                "plan_id": "ws-fidelity",
                "goal": "Preserve command whitespace",
                "steps": [{"id": "w1", "title": "Check spacing", "verify_cmd": exact_cmd}]
            }))
            .await
            .expect("set ws-fidelity");
        assert!(set_ws.success, "{:?}", set_ws.error);
        let got_ws = tool
            .execute(json!({"action": "get", "plan_id": "ws-fidelity"}))
            .await
            .expect("get ws-fidelity");
        assert!(got_ws.success);
        let parsed: ActiveTaskPlan = serde_json::from_str(&got_ws.output).expect("parse ws-fidelity");
        assert_eq!(
            parsed.steps.first().and_then(|s| s.verify_cmd.as_deref()),
            Some(exact_cmd)
        );

        // R16-QA-ISO-01: worker default_plan_id never overwrites active_plan.json.
        let worker_tool = TaskPlanTool::new(Arc::new(SecurityPolicy {
            autonomy: crate::security::AutonomyLevel::Full,
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        }))
        .with_default_plan_id(Some("worker-run123".to_owned()));
        let worker_set = worker_tool
            .execute(json!({
                "action": "set",
                "goal": "Isolated worker goal",
                "steps": [{"id": "x1", "title": "Run isolated task"}]
            }))
            .await
            .expect("worker set");
        assert!(worker_set.success);
        let active_after = load_active_plan(dir.path())
            .expect("load active")
            .expect("still active");
        assert_eq!(active_after.goal, "Main lane goal");
        assert!(dir.path().join("self/plans/plan_worker-run123.json").is_file());

        // R17-PLAN-N1: leading/trailing CR, VT, FF, and all-control verify_cmd must be rejected on set & update.
        for bad_cmd in ["abc\r", "\u{000b}abc", "abc\u{000c}", "\r\u{000b}"] {
            let bad_set = tool
                .execute(json!({
                    "action": "set",
                    "plan_id": "bad-ctrl",
                    "goal": "Reject control chars",
                    "steps": [{"id": "c1", "title": "Check", "verify_cmd": bad_cmd}]
                }))
                .await
                .expect("bad_set");
            assert!(!bad_set.success, "expected rejection for {bad_cmd:?}");
            assert!(!dir.path().join("self/plans/plan_bad-ctrl.json").exists());

            let bad_upd = tool
                .execute(json!({
                    "action": "update",
                    "plan_id": "ws-fidelity",
                    "step_id": "w1",
                    "verify_cmd": bad_cmd
                }))
                .await
                .expect("bad_upd");
            assert!(!bad_upd.success, "expected update rejection for {bad_cmd:?}");
        }
        let got_after = tool
            .execute(json!({"action": "get", "plan_id": "ws-fidelity"}))
            .await
            .expect("get ws-fidelity after");
        let parsed_after: ActiveTaskPlan = serde_json::from_str(&got_after.output).expect("parse after");
        assert_eq!(
            parsed_after.steps.first().and_then(|s| s.verify_cmd.as_deref()),
            Some(exact_cmd)
        );

        // DAG depends_on + action='next' + cycle rejection.
        let cyclic = tool
            .execute(json!({
                "action": "set",
                "plan_id": "dag-cyc",
                "goal": "Cycle test",
                "steps": [
                    {"id": "a", "title": "A", "depends_on": ["b"]},
                    {"id": "b", "title": "B", "depends_on": ["a"]}
                ]
            }))
            .await
            .expect("cyclic");
        assert!(!cyclic.success);

        let dag_set = tool
            .execute(json!({
                "action": "set",
                "plan_id": "dag-ok",
                "goal": "DAG test",
                "steps": [
                    {"id": "d2", "title": "Second", "depends_on": ["d1"]},
                    {"id": "d1", "title": "First"}
                ]
            }))
            .await
            .expect("dag set");
        assert!(dag_set.success, "{:?}", dag_set.error);
        let nxt1 = tool
            .execute(json!({"action": "next", "plan_id": "dag-ok"}))
            .await
            .expect("next 1");
        assert!(nxt1.success);
        assert!(nxt1.output.contains("\"id\": \"d1\""));

        let done_d1 = tool
            .execute(json!({"action": "update", "plan_id": "dag-ok", "step_id": "d1", "status": "done"}))
            .await
            .expect("done d1");
        assert!(done_d1.success);
        let nxt2 = tool
            .execute(json!({"action": "next", "plan_id": "dag-ok"}))
            .await
            .expect("next 2");
        assert!(nxt2.output.contains("\"id\": \"d2\""));
    }

    #[tokio::test]
    async fn parallel_batch_returns_only_ready_dag_steps_and_respects_max_workers() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        let set_res = tool
            .execute(json!({
                "action": "set",
                "plan_id": "fanout",
                "goal": "Parallelize independent modules",
                "steps": [
                    {
                        "id": "s1",
                        "title": "Build module A",
                        "verification": "module A compiles",
                        "verify_cmd": "cargo check --lib"
                    },
                    {
                        "id": "s2",
                        "title": "Build module B",
                        "verification": "module B tests pass",
                        "verify_cmd": "cargo test --lib mod_b"
                    },
                    {
                        "id": "s3",
                        "title": "Build module C"
                    },
                    {
                        "id": "s4",
                        "title": "Integrate A and B",
                        "depends_on": ["s1", "s2"]
                    }
                ]
            }))
            .await
            .expect("test: set fanout");
        assert!(set_res.success, "{:?}", set_res.error);

        let batch = tool
            .execute(json!({
                "action": "parallel_batch",
                "plan_id": "fanout",
                "max_workers": 2
            }))
            .await
            .expect("test: parallel_batch");
        assert!(batch.success, "{:?}", batch.error);

        let payload: Value = serde_json::from_str(&batch.output).expect("test: parse parallel_batch output");
        assert_eq!(payload.get("ready_count"), Some(&json!(3)));
        assert_eq!(payload.get("selected_count"), Some(&json!(2)));
        assert_eq!(payload.get("recommended_tool"), Some(&json!("sessions_spawn")));
        assert_eq!(payload.get("ready_step_ids"), Some(&json!(["s1", "s2", "s3"])));
        assert_eq!(payload.get("selected_step_ids"), Some(&json!(["s1", "s2"])));

        let spawn_args = payload
            .get("spawn_batch_arguments")
            .expect("test: spawn_batch_arguments");
        assert_eq!(spawn_args.get("action"), Some(&json!("spawn_batch")));
        assert_eq!(spawn_args.get("mode"), Some(&json!("process")));
        let tasks = spawn_args
            .get("tasks")
            .and_then(Value::as_array)
            .expect("test: tasks array");
        assert_eq!(tasks.len(), 2);

        let task0 = tasks
            .first()
            .and_then(|item| item.get("task"))
            .and_then(Value::as_str)
            .expect("test: task 0 prompt");
        assert!(task0.contains("s1"));
        assert!(task0.contains("Build module A"));
        assert!(task0.contains("module A compiles"));
        assert!(task0.contains("cargo check --lib"));
        assert!(task0.contains("task_plan(plan_id=\"worker-s1\")"));
        assert!(!task0.contains("Integrate A and B"));

        let task1 = tasks
            .get(1)
            .and_then(|item| item.get("task"))
            .and_then(Value::as_str)
            .expect("test: task 1 prompt");
        assert!(task1.contains("s2"));
        assert!(task1.contains("task_plan(plan_id=\"worker-s2\")"));

        // Ensure dependent step s4 is excluded until s1 and s2 finish.
        assert!(!batch.output.contains("Integrate A and B"));
    }

    #[tokio::test]
    async fn task_plan_promote_to_xin_and_sync_from_xin_roundtrip() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let ws = dir.path().join("workspace");
        fs::create_dir_all(&ws).expect("test: create workspace");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: ws.clone(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        let set_res = tool
            .execute(json!({
                "action": "set",
                "plan_id": "durable",
                "goal": "Persist across restarts",
                "steps": [
                    {"id": "p1", "title": "First durable step", "verify_cmd": "cargo check"},
                    {"id": "p2", "title": "Second durable step", "depends_on": ["p1"]}
                ]
            }))
            .await
            .expect("test: set durable");
        assert!(set_res.success);

        let promoted = tool
            .execute(json!({"action": "promote_to_xin", "plan_id": "durable"}))
            .await
            .expect("test: promote_to_xin");
        assert!(promoted.success, "{:?}", promoted.error);
        let prom_val: Value = serde_json::from_str(&promoted.output).expect("test: parse promote");
        assert_eq!(prom_val.get("created_new_goal"), Some(&json!(true)));
        assert_eq!(prom_val.get("created_steps"), Some(&json!(2)));
        let xin_p1 = prom_val
            .get("step_id_map")
            .and_then(|map| map.get("p1"))
            .and_then(Value::as_str)
            .expect("test: xin step id for p1");

        // Mark p1 completed directly in xin store and sync back via tool.
        let cfg = crate::xin::plan_bridge::config_for_workspace(&ws);
        crate::xin::store::complete_step(&cfg, xin_p1, "p1 verified ok").expect("test: complete p1");

        let synced = tool
            .execute(json!({"action": "sync_from_xin", "plan_id": "durable"}))
            .await
            .expect("test: sync_from_xin");
        assert!(synced.success, "{:?}", synced.error);
        let sync_val: Value = serde_json::from_str(&synced.output).expect("test: parse sync");
        assert_eq!(sync_val.get("done"), Some(&json!(1)));
        assert_eq!(sync_val.get("remaining"), Some(&json!(1)));
        assert_eq!(sync_val.get("ready_step_ids"), Some(&json!(["p2"])));
    }

    #[tokio::test]
    async fn depends_on_rejects_over_limit_without_silent_truncation() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        // Seed an existing valid plan that must remain untouched when rejected sets run.
        let seed = tool
            .execute(json!({
                "action": "set",
                "plan_id": "dep-limit",
                "goal": "Original valid goal",
                "steps": [{"id": "s1", "title": "Original step"}]
            }))
            .await
            .expect("test: seed plan");
        assert!(seed.success);

        // (a) 17 deps where the 17th is unknown -> must be rejected and preserve existing plan.
        let mut steps_unknown_17: Vec<Value> = (1..=16)
            .map(|i| json!({"id": format!("p{i}"), "title": format!("Prereq {i}")}))
            .collect();
        let mut deps_unknown_17: Vec<String> = (1..=16).map(|i| format!("p{i}")).collect();
        deps_unknown_17.push("missing_17th".to_owned());
        steps_unknown_17.push(json!({
            "id": "sink",
            "title": "Sink step",
            "depends_on": deps_unknown_17
        }));

        let res_unknown = tool
            .execute(json!({
                "action": "set",
                "plan_id": "dep-limit",
                "goal": "Should not overwrite",
                "steps": steps_unknown_17
            }))
            .await
            .expect("test: set 17 deps unknown");
        assert!(!res_unknown.success);
        assert!(
            res_unknown
                .error
                .as_deref()
                .is_some_and(|e| e.contains("maximum is 16"))
        );

        let after_unknown = tool
            .execute(json!({"action": "get", "plan_id": "dep-limit"}))
            .await
            .expect("test: get after unknown");
        let parsed_after: ActiveTaskPlan = serde_json::from_str(&after_unknown.output).expect("test: parse plan");
        assert_eq!(parsed_after.goal, "Original valid goal");

        // (b) 17 valid deps -> must be rejected explicitly (no silent truncation, no premature ready).
        let mut steps_valid_17: Vec<Value> = (1..=17)
            .map(|i| json!({"id": format!("p{i}"), "title": format!("Prereq {i}")}))
            .collect();
        let deps_valid_17: Vec<String> = (1..=17).map(|i| format!("p{i}")).collect();
        steps_valid_17.push(json!({
            "id": "sink",
            "title": "Sink step",
            "depends_on": deps_valid_17
        }));

        let res_valid = tool
            .execute(json!({
                "action": "set",
                "plan_id": "dep-limit",
                "goal": "Should also reject 17 valid deps",
                "steps": steps_valid_17
            }))
            .await
            .expect("test: set 17 valid deps");
        assert!(!res_valid.success);
        assert!(
            res_valid
                .error
                .as_deref()
                .is_some_and(|e| e.contains("declares 17 depends_on entries (maximum is 16)"))
        );

        let after_valid = tool
            .execute(json!({"action": "get", "plan_id": "dep-limit"}))
            .await
            .expect("test: get after valid 17");
        let parsed_after_valid: ActiveTaskPlan =
            serde_json::from_str(&after_valid.output).expect("test: parse plan after valid 17");
        assert_eq!(parsed_after_valid.goal, "Original valid goal");
    }

    #[tokio::test]
    async fn verify_cmd_rejects_whitespace_only_and_clears_on_exact_empty_string() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        let seeded = tool
            .execute(json!({
                "action": "set",
                "plan_id": "ws-cmd",
                "goal": "Preserve verify_cmd on whitespace-only input",
                "steps": [{"id": "s1", "title": "Check build", "verify_cmd": "cargo check --lib"}]
            }))
            .await
            .expect("test: seed ws-cmd");
        assert!(seeded.success);

        for ws_only in ["\t\n", "   ", "\n"] {
            let bad_set = tool
                .execute(json!({
                    "action": "set",
                    "plan_id": "ws-cmd-new",
                    "goal": "Reject whitespace-only verify_cmd",
                    "steps": [{"id": "s1", "title": "Check", "verify_cmd": ws_only}]
                }))
                .await
                .expect("test: bad_set whitespace");
            assert!(!bad_set.success, "expected set rejection for {ws_only:?}");
            assert!(!dir.path().join("self/plans/plan_ws-cmd-new.json").exists());

            let bad_upd = tool
                .execute(json!({
                    "action": "update",
                    "plan_id": "ws-cmd",
                    "step_id": "s1",
                    "verify_cmd": ws_only
                }))
                .await
                .expect("test: bad_upd whitespace");
            assert!(!bad_upd.success, "expected update rejection for {ws_only:?}");
        }

        // Prior verify_cmd must remain intact after rejected updates.
        let got_before = tool
            .execute(json!({"action": "get", "plan_id": "ws-cmd"}))
            .await
            .expect("test: get before clear");
        let parsed_before: ActiveTaskPlan = serde_json::from_str(&got_before.output).expect("test: parse before clear");
        assert_eq!(
            parsed_before.steps.first().and_then(|s| s.verify_cmd.as_deref()),
            Some("cargo check --lib")
        );

        // Exact empty string "" explicitly clears verify_cmd to None.
        let cleared = tool
            .execute(json!({
                "action": "update",
                "plan_id": "ws-cmd",
                "step_id": "s1",
                "verify_cmd": ""
            }))
            .await
            .expect("test: clear verify_cmd");
        assert!(cleared.success, "{:?}", cleared.error);

        let got_after = tool
            .execute(json!({"action": "get", "plan_id": "ws-cmd"}))
            .await
            .expect("test: get after clear");
        let parsed_after: ActiveTaskPlan = serde_json::from_str(&got_after.output).expect("test: parse after clear");
        assert_eq!(parsed_after.steps.first().and_then(|s| s.verify_cmd.as_deref()), None);
    }

    #[tokio::test]
    async fn set_rejects_over_max_steps_without_touching_existing_plan_and_accepts_exact_limit() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: dir.path().to_path_buf(),
            ..SecurityPolicy::default()
        });
        let tool = TaskPlanTool::new(policy);

        // Seed an existing plan and capture its exact bytes on disk.
        let seeded = tool
            .execute(json!({
                "action": "set",
                "plan_id": "step-cap",
                "goal": "Existing valid plan",
                "steps": [{"id": "orig", "title": "Keep untouched"}]
            }))
            .await
            .expect("test: seed step-cap");
        assert!(seeded.success, "{:?}", seeded.error);

        let plan_file = dir.path().join("self/plans/plan_step-cap.json");
        let before_bytes = fs::read(&plan_file).expect("test: read seeded plan bytes");

        // 33 steps must fail explicitly and leave the existing plan file untouched byte-for-byte.
        let steps_33: Vec<Value> = (1..=33)
            .map(|i| json!({"id": format!("s{i}"), "title": format!("Step {i}")}))
            .collect();
        let rejected = tool
            .execute(json!({
                "action": "set",
                "plan_id": "step-cap",
                "goal": "Too many steps",
                "steps": steps_33
            }))
            .await
            .expect("test: set 33 steps");
        assert!(!rejected.success);
        assert!(
            rejected
                .error
                .as_deref()
                .is_some_and(|e| e.contains("plan declares 33 steps (maximum is 32)")),
            "unexpected error: {:?}",
            rejected.error
        );
        let after_bytes = fs::read(&plan_file).expect("test: read plan bytes after rejection");
        assert_eq!(after_bytes, before_bytes);

        // Exactly 32 steps must be accepted and persisted completely.
        let steps_32: Vec<Value> = (1..=32)
            .map(|i| json!({"id": format!("s{i}"), "title": format!("Step {i}")}))
            .collect();
        let accepted = tool
            .execute(json!({
                "action": "set",
                "plan_id": "step-cap",
                "goal": "Exactly max steps",
                "steps": steps_32
            }))
            .await
            .expect("test: set 32 steps");
        assert!(accepted.success, "{:?}", accepted.error);
        let parsed: ActiveTaskPlan = serde_json::from_str(&accepted.output).expect("test: parse 32-step plan");
        assert_eq!(parsed.steps.len(), 32);
        assert_eq!(parsed.steps.last().map(|s| s.id.as_str()), Some("s32"));
    }
}
