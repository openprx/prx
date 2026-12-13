//! Durable persistence bridge between `task_plan` working plans and the `xin`
//! SQLite Goal/Step DAG store (`<workspace>/xin/tasks.db`).
//!
//! Promoting an [`ActiveTaskPlan`] into `xin` allows multi-step engineering
//! work to survive process restarts, provider outages, and unattended runs,
//! while [`sync_plan_from_xin`] pulls live `xin` step transitions back into the
//! active plan checkpoint.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::cron::{JobCreator, ScheduledDeliver};
use crate::security::agent_level::CreatorStamp;
use crate::tools::execution::JobOrigin;
use crate::tools::task_plan::{ActiveTaskPlan, PlanStep, PlanStepStatus};
use crate::xin::store;
use crate::xin::types::{
    ExecutionMode, GoalStatus, NewXinGoal, NewXinStep, StepStatus, TaskKind, TaskPriority, XinStep, XinWorkLink,
};

const BRIDGE_WORKER_ID: &str = "task-plan-bridge";
const BRIDGE_LEASE_TTL_SECS: u64 = 60;
const MAX_XIN_KEY_BASE_LEN: usize = 54;
const MAX_XIN_NOTE_CHARS: usize = 220;
const MAX_STEP_NOTES_CHARS: usize = 400;

/// Result of promoting an [`ActiveTaskPlan`] into `<workspace>/xin/tasks.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XinPromotionReport {
    pub goal_id: String,
    pub created_new_goal: bool,
    pub created_steps: usize,
    pub auto_run: bool,
    pub step_id_map: BTreeMap<String, String>,
}

/// Result of synchronizing live `xin` step states back into an [`ActiveTaskPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XinSyncReport {
    pub goal_id: String,
    pub updated_steps: usize,
    pub done: usize,
    pub total: usize,
    pub remaining: usize,
}

/// Construct a minimal [`Config`] rooted at `workspace_dir` so `xin::store`
/// resolves `<workspace_dir>/xin/tasks.db`.
pub(crate) fn config_for_workspace(workspace_dir: &Path) -> Config {
    let config_dir = workspace_dir.parent().unwrap_or(workspace_dir);
    Config {
        workspace_dir: workspace_dir.to_path_buf(),
        config_path: config_dir.join("config.toml"),
        ..Config::default()
    }
}

/// Promote `plan` into the durable `xin` Goal/Step store under `workspace_dir`
/// as a paused durable checkpoint (`auto_run = false`) so background `xin`
/// runners do not race foreground `sessions_spawn` execution.
#[cfg(test)]
pub fn promote_plan_to_xin(workspace_dir: &Path, plan_id: &str, plan: &ActiveTaskPlan) -> Result<XinPromotionReport> {
    promote_plan_to_xin_with_mode(workspace_dir, plan_id, plan, false)
}

/// Promote `plan` into the durable `xin` Goal/Step store under `workspace_dir`.
///
/// Promotion is idempotent: if `plan.xin_goal_id` already resolves to an
/// existing `xin` goal, that goal is reused (`created_new_goal: false`) and
/// only steps missing from `plan.xin_step_map` (or deleted from the goal) are
/// inserted. Steps are inserted in topological order so every `depends_on`
/// dependency maps to an already-created `xin` step.
///
/// When `auto_run` is `false` (default), the goal is paused (`enabled = false`)
/// BEFORE any steps are added so background `xin` runners never race active
/// foreground execution. Pass `auto_run = true` to explicitly hand off to
/// unattended background `xin` execution.
pub fn promote_plan_to_xin_with_mode(
    workspace_dir: &Path,
    plan_id: &str,
    plan: &ActiveTaskPlan,
    auto_run: bool,
) -> Result<XinPromotionReport> {
    if plan.steps.is_empty() {
        bail!("cannot promote empty task plan '{plan_id}' to xin");
    }

    let ordered_steps = topological_order(&plan.steps)?;
    let cfg = config_for_workspace(workspace_dir);
    let creator = CreatorStamp::default();

    let (goal_id, created_new_goal, mut goal_enabled) = match plan.xin_goal_id.as_deref() {
        Some(existing_id) => match store::get_goal(&cfg, existing_id) {
            Ok(goal) => (goal.id, false, goal.enabled),
            Err(err) if err.downcast_ref::<store::JobLookupError>().is_some() => {
                let goal = create_goal_for_plan(&cfg, plan_id, plan, &creator)?;
                (goal.id, true, goal.enabled)
            }
            Err(err) => return Err(err),
        },
        None => {
            let goal = create_goal_for_plan(&cfg, plan_id, plan, &creator)?;
            (goal.id, true, goal.enabled)
        }
    };

    // Pause before adding steps when `auto_run` is false so there is zero
    // race window with the in-process `xin` scheduler.
    if !auto_run && goal_enabled {
        store::pause_goal(&cfg, &goal_id).with_context(|| format!("failed pausing promoted xin goal '{goal_id}'"))?;
        goal_enabled = false;
    }

    let existing_steps = if created_new_goal {
        Vec::new()
    } else {
        store::list_steps(&cfg, &goal_id)?
    };
    let mut existing_by_id: HashMap<String, XinStep> = HashMap::with_capacity(existing_steps.len());
    let mut used_keys: HashSet<String> = HashSet::with_capacity(existing_steps.len().saturating_add(plan.steps.len()));
    for step in existing_steps {
        used_keys.insert(step.key.clone());
        existing_by_id.insert(step.id.clone(), step);
    }

    let mut step_id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut plan_to_xin_key: HashMap<String, String> = HashMap::with_capacity(plan.steps.len());
    let mut created_steps: usize = 0;

    for step in ordered_steps {
        if !created_new_goal {
            if let Some(existing_xin_id) = plan.xin_step_map.get(&step.id) {
                if let Some(existing_step) = existing_by_id.get(existing_xin_id) {
                    // Propagate locally finished foreground steps up to xin on re-promote.
                    if matches!(existing_step.status, StepStatus::Pending | StepStatus::Stale) {
                        match step.status {
                            PlanStepStatus::Skipped => {
                                store::skip_step(&cfg, &existing_step.id).with_context(|| {
                                    format!("failed marking existing step '{}' skipped in xin", step.id)
                                })?;
                            }
                            PlanStepStatus::Done => {
                                complete_or_skip_done_step(&cfg, existing_step, step)?;
                            }
                            PlanStepStatus::Pending | PlanStepStatus::InProgress | PlanStepStatus::Blocked => {}
                        }
                    }
                    step_id_map.insert(step.id.clone(), existing_xin_id.clone());
                    plan_to_xin_key.insert(step.id.clone(), existing_step.key.clone());
                    continue;
                }
            }
        }

        let mut dep_keys = Vec::with_capacity(step.depends_on.len());
        for dep_plan_id in &step.depends_on {
            let Some(dep_key) = plan_to_xin_key.get(dep_plan_id) else {
                bail!(
                    "cannot promote step '{}' before prerequisite '{}' is mapped in xin",
                    step.id,
                    dep_plan_id
                );
            };
            dep_keys.push(dep_key.clone());
        }

        let xin_key = allocate_xin_step_key(&step.id, &mut used_keys);
        let new_step = NewXinStep {
            key: Some(xin_key),
            depends_on: Some(dep_keys),
            name: step.title.clone(),
            description: step.verification.clone(),
            execution_mode: ExecutionMode::AgentSession,
            payload: build_step_payload(plan_id, &plan.goal, step),
            max_attempts: None,
            retry_backoff_secs: None,
            provider: None,
            model: None,
            approval_grant_json: None,
            lease_ttl_secs: 0,
        };

        let created = store::add_step_with_creator_stamp(&cfg, &goal_id, &new_step, JobCreator::AgentTool, &creator)
            .with_context(|| format!("failed adding xin step for plan step '{}'", step.id))?;

        match step.status {
            PlanStepStatus::Skipped => {
                store::skip_step(&cfg, &created.id)
                    .with_context(|| format!("failed marking promoted step '{}' skipped in xin", step.id))?;
            }
            PlanStepStatus::Done => {
                complete_or_skip_done_step(&cfg, &created, step)?;
            }
            PlanStepStatus::Pending | PlanStepStatus::InProgress | PlanStepStatus::Blocked => {}
        }

        step_id_map.insert(step.id.clone(), created.id);
        plan_to_xin_key.insert(step.id.clone(), created.key);
        created_steps = created_steps.saturating_add(1);
    }

    // Resume only after all steps and dependencies are persisted.
    if auto_run && !goal_enabled {
        store::resume_goal(&cfg, &goal_id).with_context(|| format!("failed enabling promoted xin goal '{goal_id}'"))?;
        goal_enabled = true;
    }

    Ok(XinPromotionReport {
        goal_id,
        created_new_goal,
        created_steps,
        auto_run: goal_enabled,
        step_id_map,
    })
}

/// Synchronize live `xin` step statuses and latest output summaries back into
/// `plan` using `plan.xin_goal_id` and `plan.xin_step_map`.
pub fn sync_plan_from_xin(workspace_dir: &Path, plan: &mut ActiveTaskPlan) -> Result<XinSyncReport> {
    let Some(goal_id) = plan.xin_goal_id.clone() else {
        bail!("task plan is not linked to a xin goal; run promote_to_xin first");
    };

    let cfg = config_for_workspace(workspace_dir);
    let goal =
        store::get_goal(&cfg, &goal_id).with_context(|| format!("linked xin goal '{goal_id}' could not be loaded"))?;
    let xin_steps =
        store::list_steps(&cfg, &goal_id).with_context(|| format!("failed listing steps for xin goal '{goal_id}'"))?;
    let blocked_ids = store::blocked_step_ids(&xin_steps);
    let by_id: HashMap<&str, &XinStep> = xin_steps.iter().map(|s| (s.id.as_str(), s)).collect();

    let mut updated_steps: usize = 0;
    for plan_step in &mut plan.steps {
        let Some(xin_step_id) = plan.xin_step_map.get(&plan_step.id) else {
            continue;
        };
        let Some(xin_step) = by_id.get(xin_step_id.as_str()).copied() else {
            continue;
        };

        let mapped_status = map_xin_step_status(
            &xin_step.status,
            blocked_ids.contains(xin_step.id.as_str()),
            &goal.status,
        );
        // When a promoted goal is paused (passive checkpoint), do not regress
        // steps already completed or skipped by foreground execution back to pending.
        let preserve_foreground_terminal = !goal.enabled
            && matches!(xin_step.status, StepStatus::Pending | StepStatus::Stale)
            && matches!(plan_step.status, PlanStepStatus::Done | PlanStepStatus::Skipped);
        let status_changed = !preserve_foreground_terminal && plan_step.status != mapped_status;
        if status_changed {
            plan_step.status = mapped_status;
        }

        let notes_changed = append_xin_output_note(plan_step, xin_step);
        if status_changed || notes_changed {
            updated_steps = updated_steps.saturating_add(1);
        }
    }

    if updated_steps > 0 {
        plan.updated_at = Utc::now();
    }

    let total = plan.steps.len();
    let done = plan
        .steps
        .iter()
        .filter(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
        .count();
    let remaining = plan.steps.iter().filter(|s| s.status.is_unfinished()).count();

    Ok(XinSyncReport {
        goal_id,
        updated_steps,
        done,
        total,
        remaining,
    })
}

fn create_goal_for_plan(
    cfg: &Config,
    plan_id: &str,
    plan: &ActiveTaskPlan,
    creator: &CreatorStamp,
) -> Result<crate::xin::types::XinGoal> {
    let name = if plan.goal.trim().is_empty() {
        format!("Task plan {plan_id}")
    } else {
        plan.goal.clone()
    };
    let (default_provider, default_model) = crate::context::call::model().map_or((None, None), |(provider, model)| {
        (Some(provider.to_string()), Some(model.to_string()))
    });
    let new_goal = NewXinGoal {
        owner_id: None,
        topic_id: None,
        parent_task_id: None,
        source_message_event_id: None,
        origin_link: XinWorkLink::default(),
        name,
        description: Some(build_goal_description(plan_id, plan)),
        kind: TaskKind::User,
        priority: TaskPriority::Normal,
        deliver: ScheduledDeliver::Note,
        default_provider,
        default_model,
        initial_steps: Vec::new(),
    };
    store::add_goal_with_creator_stamp(cfg, &new_goal, &JobOrigin::Unattributed, JobCreator::AgentTool, creator)
        .with_context(|| format!("failed creating xin goal for task plan '{plan_id}'"))
}

fn complete_or_skip_done_step(cfg: &Config, created: &XinStep, step: &PlanStep) -> Result<()> {
    let output = step
        .notes
        .as_deref()
        .unwrap_or("Already completed in task_plan before xin promotion.");
    if let Some(lease) = store::claim_step_with_lease(cfg, &created.id, BRIDGE_WORKER_ID, BRIDGE_LEASE_TTL_SECS)? {
        let committed = store::complete_step_with_lease(cfg, &created.id, &lease, output)?;
        if committed {
            return Ok(());
        }
    }
    if store::complete_step(cfg, &created.id, output).is_ok() {
        return Ok(());
    }
    store::skip_step(cfg, &created.id)
        .with_context(|| format!("failed marking already-done step '{}' satisfied in xin", step.id))?;
    Ok(())
}

fn build_goal_description(plan_id: &str, plan: &ActiveTaskPlan) -> String {
    let mut lines = vec![format!("Promoted from task_plan '{plan_id}'.")];
    if !plan.touched_files.is_empty() {
        lines.push(format!("Touched files: {}", plan.touched_files.join(", ")));
    }
    if !plan.open_risks.is_empty() {
        lines.push(format!("Open risks: {}", plan.open_risks.join("; ")));
    }
    if let Some(last_verification) = &plan.last_verification {
        lines.push(format!("Last verification: {last_verification}"));
    }
    lines.join("\n")
}

fn build_step_payload(plan_id: &str, goal: &str, step: &PlanStep) -> String {
    let mut parts = vec![format!("Goal: {goal}"), format!("Step [{}]: {}", step.id, step.title)];
    if let Some(verification) = &step.verification {
        parts.push(format!("Verification criteria: {verification}"));
    }
    if let Some(verify_cmd) = &step.verify_cmd {
        parts.push(format!("Verification command:\n{verify_cmd}"));
    }
    if let Some(notes) = &step.notes {
        parts.push(format!("Notes: {notes}"));
    }
    parts.push(format!(
        "Track progress with task_plan(plan_id='{plan_id}', step_id='{}') and verify before completing.",
        step.id
    ));
    parts.join("\n")
}

fn map_xin_step_status(status: &StepStatus, is_blocked: bool, goal_status: &GoalStatus) -> PlanStepStatus {
    match status {
        StepStatus::Completed => PlanStepStatus::Done,
        StepStatus::Running | StepStatus::Claimed => PlanStepStatus::InProgress,
        StepStatus::Failed => PlanStepStatus::Blocked,
        StepStatus::Skipped => PlanStepStatus::Skipped,
        StepStatus::Pending | StepStatus::Stale => {
            if is_blocked {
                PlanStepStatus::Blocked
            } else if *goal_status == GoalStatus::Cancelled {
                PlanStepStatus::Skipped
            } else {
                PlanStepStatus::Pending
            }
        }
    }
}

fn summarize_output(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn append_xin_output_note(plan_step: &mut PlanStep, xin_step: &XinStep) -> bool {
    let Some(summary) = xin_step
        .last_output
        .as_deref()
        .map(|raw| summarize_output(raw, MAX_XIN_NOTE_CHARS))
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let entry = format!("[xin:{}] {summary}", xin_step.status.as_str());
    if plan_step
        .notes
        .as_deref()
        .is_some_and(|existing| existing.contains(&entry))
    {
        return false;
    }
    let updated = match plan_step.notes.as_deref() {
        Some(existing) if !existing.trim().is_empty() => format!("{existing} | {entry}"),
        _ => entry,
    };
    plan_step.notes = Some(updated.chars().take(MAX_STEP_NOTES_CHARS).collect());
    true
}

/// Deterministic topological order over `steps`, preserving original step order
/// among ready nodes. Rejects duplicate IDs, unknown dependencies, and cycles.
fn topological_order(steps: &[PlanStep]) -> Result<Vec<&PlanStep>> {
    let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        if index_by_id.insert(step.id.as_str(), idx).is_some() {
            bail!("duplicate plan step id '{}'", step.id);
        }
    }

    let mut indegree: Vec<usize> = vec![0; steps.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];

    for (idx, step) in steps.iter().enumerate() {
        let mut seen_deps: HashSet<usize> = HashSet::with_capacity(step.depends_on.len());
        for dep_id in &step.depends_on {
            let Some(&dep_idx) = index_by_id.get(dep_id.as_str()) else {
                bail!("plan step '{}' depends on unknown step '{}'", step.id, dep_id);
            };
            if dep_idx == idx {
                bail!("plan step '{}' cannot depend on itself", step.id);
            }
            if seen_deps.insert(dep_idx) {
                if let Some(count) = indegree.get_mut(idx) {
                    *count = count.saturating_add(1);
                }
                if let Some(children) = dependents.get_mut(dep_idx) {
                    children.push(idx);
                }
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse(idx));
        }
    }

    let mut ordered: Vec<&PlanStep> = Vec::with_capacity(steps.len());
    while let Some(Reverse(idx)) = ready.pop() {
        if let Some(step) = steps.get(idx) {
            ordered.push(step);
        }
        if let Some(children) = dependents.get(idx) {
            for &child_idx in children {
                if let Some(deg) = indegree.get_mut(child_idx) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push(Reverse(child_idx));
                    }
                }
            }
        }
    }

    if ordered.len() != steps.len() {
        bail!("task plan contains a cyclic dependency");
    }
    Ok(ordered)
}

/// Sanitize a plan step ID into a valid unique `xin` step key matching
/// `^[a-z0-9][a-z0-9_-]{0,63}$`.
fn allocate_xin_step_key(raw_id: &str, used_keys: &mut HashSet<String>) -> String {
    let mut base = String::with_capacity(raw_id.len().min(MAX_XIN_KEY_BASE_LEN));
    for ch in raw_id.chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            ch.to_ascii_lowercase()
        } else if matches!(ch, '_' | '-') {
            ch
        } else {
            '-'
        };
        base.push(mapped);
        if base.len() >= MAX_XIN_KEY_BASE_LEN {
            break;
        }
    }
    let starts_valid = base
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let candidate_base = if starts_valid {
        base
    } else if base.is_empty() {
        "step".to_owned()
    } else {
        let mut prefixed = format!("s-{base}");
        prefixed.truncate(MAX_XIN_KEY_BASE_LEN);
        prefixed
    };

    if used_keys.insert(candidate_base.clone()) {
        return candidate_base;
    }
    for suffix in 2_u32.. {
        let candidate = format!("{candidate_base}-{suffix}");
        if used_keys.insert(candidate.clone()) {
            return candidate;
        }
    }
    candidate_base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plan() -> ActiveTaskPlan {
        ActiveTaskPlan {
            schema_version: 1,
            goal: "Ship autonomous DAG bridge".to_owned(),
            steps: vec![
                PlanStep {
                    id: "s2".to_owned(),
                    title: "Wire sync back to plan".to_owned(),
                    status: PlanStepStatus::Pending,
                    depends_on: vec!["s1".to_owned()],
                    verification: Some("unit test passes".to_owned()),
                    verify_cmd: Some("cargo test --lib xin::plan_bridge".to_owned()),
                    notes: None,
                },
                PlanStep {
                    id: "s1".to_owned(),
                    title: "Create xin goal and steps".to_owned(),
                    status: PlanStepStatus::Pending,
                    depends_on: Vec::new(),
                    verification: Some("goal stored in tasks.db".to_owned()),
                    verify_cmd: Some("cargo check --lib".to_owned()),
                    notes: None,
                },
                PlanStep {
                    id: "s0".to_owned(),
                    title: "Pre-completed prerequisite".to_owned(),
                    status: PlanStepStatus::Done,
                    depends_on: Vec::new(),
                    verification: Some("done locally".to_owned()),
                    verify_cmd: None,
                    notes: Some("verified before promotion".to_owned()),
                },
            ],
            touched_files: vec!["src/xin/plan_bridge.rs".to_owned()],
            open_risks: vec!["SQLite lock contention".to_owned()],
            last_verification: None,
            updated_at: Utc::now(),
            xin_goal_id: None,
            xin_step_map: BTreeMap::new(),
        }
    }

    #[test]
    fn promote_complete_sync_and_idempotent_repromote_roundtrip() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let ws = dir.path().join("workspace");
        std::fs::create_dir_all(&ws).expect("test: create workspace dir");

        let mut plan = sample_plan();

        // 1. Initial promotion inserts steps in topological order, defaults to paused
        // (`auto_run = false`) to avoid racing foreground `sessions_spawn`, and marks
        // already-Done step completed.
        let report1 = promote_plan_to_xin(&ws, "active", &plan).expect("test: initial promote");
        assert!(report1.created_new_goal);
        assert!(!report1.auto_run);
        assert_eq!(report1.created_steps, 3);
        assert_eq!(report1.step_id_map.len(), 3);

        plan.xin_goal_id = Some(report1.goal_id.clone());
        plan.xin_step_map = report1.step_id_map.clone();

        let cfg = config_for_workspace(&ws);
        let goal1 = store::get_goal(&cfg, &report1.goal_id).expect("test: load goal");
        assert!(!goal1.enabled, "default promote_to_xin must create paused xin goal");
        let xin_steps = store::list_steps(&cfg, &report1.goal_id).expect("test: list xin steps");
        assert_eq!(xin_steps.len(), 3);

        let xin_s0_id = report1.step_id_map.get("s0").expect("test: s0 mapped");
        let xin_s1_id = report1.step_id_map.get("s1").expect("test: s1 mapped");
        let xin_s2_id = report1.step_id_map.get("s2").expect("test: s2 mapped");

        let xin_s0 = xin_steps.iter().find(|s| &s.id == xin_s0_id).expect("test: find s0");
        assert_eq!(xin_s0.status, StepStatus::Completed);

        let xin_s2 = xin_steps.iter().find(|s| &s.id == xin_s2_id).expect("test: find s2");
        assert_eq!(xin_s2.depends_on, vec![xin_s1_id.clone()]);
        assert!(xin_s2.payload.contains("cargo test --lib xin::plan_bridge"));
        assert!(xin_s2.payload.contains("unit test passes"));

        // 2. Complete s1 in xin and sync back into plan.
        store::complete_step(&cfg, xin_s1_id, "s1 passed cargo check").expect("test: complete s1 in xin");

        let sync = sync_plan_from_xin(&ws, &mut plan).expect("test: sync from xin");
        assert_eq!(sync.goal_id, report1.goal_id);
        assert!(sync.updated_steps >= 1);
        assert_eq!(sync.done, 2);
        assert_eq!(sync.total, 3);
        assert_eq!(sync.remaining, 1);

        let plan_s1 = plan.steps.iter().find(|s| s.id == "s1").expect("test: plan s1");
        assert_eq!(plan_s1.status, PlanStepStatus::Done);
        assert!(
            plan_s1
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("s1 passed cargo check"))
        );

        // 3. Re-promoting the same plan reuses the goal and creates 0 duplicate steps.
        let report2 = promote_plan_to_xin(&ws, "active", &plan).expect("test: idempotent repromote");
        assert!(!report2.created_new_goal);
        assert_eq!(report2.goal_id, report1.goal_id);
        assert_eq!(report2.created_steps, 0);
        assert_eq!(report2.step_id_map, report1.step_id_map);

        // 4. Appending a new step and re-promoting adds only the new step with mapped dependency.
        plan.steps.push(PlanStep {
            id: "s3".to_owned(),
            title: "Run final regression".to_owned(),
            status: PlanStepStatus::Pending,
            depends_on: vec!["s2".to_owned()],
            verification: Some("all tests green".to_owned()),
            verify_cmd: None,
            notes: None,
        });
        let report3 = promote_plan_to_xin(&ws, "active", &plan).expect("test: incremental repromote");
        assert!(!report3.created_new_goal);
        assert_eq!(report3.goal_id, report1.goal_id);
        assert_eq!(report3.created_steps, 1);
        let xin_s3_id = report3.step_id_map.get("s3").expect("test: s3 mapped");
        let xin_s3 = store::get_step(&cfg, xin_s3_id).expect("test: load s3");
        assert_eq!(xin_s3.depends_on, vec![xin_s2_id.clone()]);

        // 5. Locally completing s2 on a paused goal survives sync_from_xin and propagates on re-promote.
        let plan_s2 = plan.steps.iter_mut().find(|s| s.id == "s2").expect("test: plan s2");
        plan_s2.status = PlanStepStatus::Done;
        plan_s2.notes = Some("completed by foreground worker".to_owned());

        let sync_paused = sync_plan_from_xin(&ws, &mut plan).expect("test: sync paused goal");
        assert_eq!(sync_paused.done, 3);
        assert_eq!(
            plan.steps.iter().find(|s| s.id == "s2").expect("test: s2").status,
            PlanStepStatus::Done
        );

        let report_enable =
            promote_plan_to_xin_with_mode(&ws, "active", &plan, true).expect("test: enable auto_run on repromote");
        assert!(report_enable.auto_run);
        let goal_enabled = store::get_goal(&cfg, &report1.goal_id).expect("test: load enabled goal");
        assert!(goal_enabled.enabled);
        let xin_s2_after = store::get_step(&cfg, xin_s2_id).expect("test: load s2 after repromote");
        assert_eq!(xin_s2_after.status, StepStatus::Completed);
    }
}
