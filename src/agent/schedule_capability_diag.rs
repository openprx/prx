//! Deterministic capability diagnostics and single-source guard across scheduling contexts.

use anyhow::Context as _;
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static REGISTRY_FILE_LOCK: Mutex<()> = Mutex::new(());
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
const SCHEDULE_SOURCES_REL_PATH: &str = "state/schedule-sources.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleExecutionContext {
    #[serde(alias = "main")]
    MainChat,
    ChatSchedule,
    #[serde(rename = "cron", alias = "cron_agent")]
    CronAgent,
    #[serde(rename = "xin", alias = "xin_agent")]
    XinAgent,
    #[serde(alias = "process")]
    ProcessWorker,
}

impl ScheduleExecutionContext {
    pub const ALL: [Self; 5] = [
        Self::MainChat,
        Self::ChatSchedule,
        Self::CronAgent,
        Self::XinAgent,
        Self::ProcessWorker,
    ];
    pub const SCHEDULING_FOUR: [Self; 4] = [Self::MainChat, Self::CronAgent, Self::ChatSchedule, Self::XinAgent];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MainChat => "main_chat",
            Self::ChatSchedule => "chat_schedule",
            Self::CronAgent => "cron",
            Self::XinAgent => "xin",
            Self::ProcessWorker => "process_worker",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(raw.trim().to_string())).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredCapability {
    OrdinaryWorkspaceTools,
    ProjectCoord,
    #[serde(rename = "sessions_spawn:task", alias = "sessions_spawn_task")]
    SessionsSpawnTask,
    #[serde(rename = "sessions_spawn:process", alias = "sessions_spawn_process")]
    SessionsSpawnProcess,
    ManagedSession,
    ChatSchedule,
}

impl RequiredCapability {
    pub const ALL: [Self; 6] = [
        Self::OrdinaryWorkspaceTools,
        Self::ProjectCoord,
        Self::SessionsSpawnTask,
        Self::SessionsSpawnProcess,
        Self::ManagedSession,
        Self::ChatSchedule,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrdinaryWorkspaceTools => "ordinary_workspace_tools",
            Self::ProjectCoord => "project_coord",
            Self::SessionsSpawnTask => "sessions_spawn:task",
            Self::SessionsSpawnProcess => "sessions_spawn:process",
            Self::ManagedSession => "managed_session",
            Self::ChatSchedule => "chat_schedule",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(raw.trim().to_string())).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleCapabilityProfile {
    pub context: ScheduleExecutionContext,
    pub ordinary_workspace_tools: bool,
    pub project_coord: bool,
    pub sessions_spawn_task: bool,
    pub sessions_spawn_process: bool,
    pub managed_session: bool,
    pub chat_schedule: bool,
}

impl ScheduleCapabilityProfile {
    #[must_use]
    pub const fn allows(self, cap: RequiredCapability) -> bool {
        match cap {
            RequiredCapability::OrdinaryWorkspaceTools => self.ordinary_workspace_tools,
            RequiredCapability::ProjectCoord => self.project_coord,
            RequiredCapability::SessionsSpawnTask => self.sessions_spawn_task,
            RequiredCapability::SessionsSpawnProcess => self.sessions_spawn_process,
            RequiredCapability::ManagedSession => self.managed_session,
            RequiredCapability::ChatSchedule => self.chat_schedule,
        }
    }

    #[must_use]
    pub fn allowed_capabilities(self) -> Vec<RequiredCapability> {
        RequiredCapability::ALL
            .into_iter()
            .filter(|c| self.allows(*c))
            .collect()
    }

    #[must_use]
    pub fn unavailable_capabilities(self) -> Vec<RequiredCapability> {
        RequiredCapability::ALL
            .into_iter()
            .filter(|c| !self.allows(*c))
            .collect()
    }

    #[must_use]
    pub fn summary_line(self) -> String {
        let (allowed, unavail, ctx) = (
            join_caps(&self.allowed_capabilities()),
            self.unavailable_capabilities(),
            self.context.as_str(),
        );
        if unavail.is_empty() {
            format!("[Execution Context Capabilities] context={ctx} allowed=[{allowed}] unavailable=[none]")
        } else {
            format!(
                "[Execution Context Capabilities] context={ctx} allowed=[{allowed}] unavailable=[{}] handoff=\"Record state via project_coord and hand off session-only dispatch to main_chat or chat_schedule; do not expand scheduler permissions.\"",
                join_caps(&unavail)
            )
        }
    }
}

#[must_use]
pub const fn capability_profile(context: ScheduleExecutionContext) -> ScheduleCapabilityProfile {
    let s = matches!(
        context,
        ScheduleExecutionContext::MainChat | ScheduleExecutionContext::ChatSchedule
    );
    ScheduleCapabilityProfile {
        context,
        ordinary_workspace_tools: true,
        project_coord: true,
        sessions_spawn_task: s,
        sessions_spawn_process: s,
        managed_session: s,
        chat_schedule: s,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CapabilityCheckOutcome {
    Allowed {
        context: ScheduleExecutionContext,
        capabilities: ScheduleCapabilityProfile,
    },
    DeniedMissingCapability {
        context: ScheduleExecutionContext,
        missing: Vec<RequiredCapability>,
        allowed: Vec<RequiredCapability>,
        handoff_guidance: String,
    },
}

#[must_use]
pub fn diagnose_task_requirements(
    context: ScheduleExecutionContext,
    required_capabilities: &[RequiredCapability],
) -> CapabilityCheckOutcome {
    let profile = capability_profile(context);
    let mut missing = Vec::new();
    for &cap in required_capabilities {
        if !profile.allows(cap) && !missing.contains(&cap) {
            missing.push(cap);
        }
    }
    if missing.is_empty() {
        return CapabilityCheckOutcome::Allowed {
            context,
            capabilities: profile,
        };
    }
    let (names, ctx) = (join_caps(&missing), context.as_str());
    let handoff_guidance = if context == ScheduleExecutionContext::ProcessWorker {
        format!(
            "Pre-execution refused in `process_worker`: missing [{names}] (child worker depth-1 cap). Record deliverable or blocker via `project_coord` and return to parent `main_chat` / `chat_schedule`; do not bypass child depth or expand worker permissions."
        )
    } else {
        format!(
            "Pre-execution refused in `{ctx}`: missing [{names}]. Record state via `project_coord` and hand off session-only dispatch to `main_chat` or single-source `chat_schedule`; do not expand scheduler permissions."
        )
    };
    CapabilityCheckOutcome::DeniedMissingCapability {
        context,
        missing,
        allowed: profile.allowed_capabilities(),
        handoff_guidance,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleSourceKind {
    MainChat,
    ChatSchedule,
    Cron,
    Xin,
}

impl ScheduleSourceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MainChat => "main_chat",
            Self::ChatSchedule => "chat_schedule",
            Self::Cron => "cron",
            Self::Xin => "xin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectScheduleSourceEntry {
    pub project_key: String,
    pub active_source: Option<ScheduleSourceKind>,
    pub paused_source: Option<ScheduleSourceKind>,
    pub updated_at_rfc3339: String,
    pub note: Option<String>,
}

type StoreMap = BTreeMap<String, ProjectScheduleSourceEntry>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScheduleSourceGuardOutcome {
    Acquired {
        project_key: String,
        active_source: ScheduleSourceKind,
    },
    Conflict {
        project_key: String,
        active_source: ScheduleSourceKind,
        attempted_source: ScheduleSourceKind,
    },
    Paused {
        project_key: String,
        paused_source: ScheduleSourceKind,
    },
}

impl ScheduleSourceGuardOutcome {
    #[must_use]
    pub const fn is_acquired(&self) -> bool {
        matches!(self, Self::Acquired { .. })
    }

    #[must_use]
    pub fn refusal_message(&self) -> Option<String> {
        match self {
            Self::Acquired { .. } => None,
            Self::Conflict {
                project_key,
                active_source,
                attempted_source,
            } => Some(format!(
                "Single-schedule-source guard refused `{}` for project `{project_key}`: `{}` is currently active. Pause or switch `{}` before activating `{}` so duplicate triggers cannot fire.",
                attempted_source.as_str(),
                active_source.as_str(),
                active_source.as_str(),
                attempted_source.as_str()
            )),
            Self::Paused {
                project_key,
                paused_source,
            } => Some(format!(
                "Schedule source `{}` is paused for project `{project_key}`; explicitly activate or switch before firing.",
                paused_source.as_str()
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleSourceRegistry {
    path: PathBuf,
}

impl ScheduleSourceRegistry {
    #[must_use]
    pub fn for_workspace(workspace_dir: &Path) -> Self {
        Self {
            path: workspace_dir.join(SCHEDULE_SOURCES_REL_PATH),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn inspect(&self, project_key: &str) -> anyhow::Result<Option<ProjectScheduleSourceEntry>> {
        self.mutate(project_key, |k, s| (false, s.get(k).cloned()))
    }

    pub fn activate_source(
        &self,
        key: &str,
        src: ScheduleSourceKind,
        note: Option<&str>,
    ) -> anyhow::Result<ScheduleSourceGuardOutcome> {
        self.claim(key, src, true, note)
    }

    pub fn try_fire(&self, key: &str, src: ScheduleSourceKind) -> anyhow::Result<ScheduleSourceGuardOutcome> {
        self.claim(key, src, false, None)
    }

    pub fn pause_source(&self, key: &str, src: ScheduleSourceKind) -> anyhow::Result<bool> {
        self.set_source_state(key, src, true)
    }

    pub fn release_source(&self, key: &str, src: ScheduleSourceKind) -> anyhow::Result<bool> {
        self.set_source_state(key, src, false)
    }

    fn claim(
        &self,
        key: &str,
        src: ScheduleSourceKind,
        resume: bool,
        note: Option<&str>,
    ) -> anyhow::Result<ScheduleSourceGuardOutcome> {
        self.mutate(key, |k, s| {
            let cur = s.get(k);
            if let Some(act) = cur.and_then(|e| e.active_source) {
                if act != src {
                    return (false, out_conf(k, act, src));
                }
                if !resume {
                    return (false, out_acq(k, src));
                }
            } else if !resume && cur.and_then(|e| e.paused_source) == Some(src) {
                return (
                    false,
                    ScheduleSourceGuardOutcome::Paused {
                        project_key: k.to_string(),
                        paused_source: src,
                    },
                );
            }
            let paused_source = cur.and_then(|e| e.paused_source).filter(|p| *p != src);
            let updated_at_rfc3339 = Utc::now().to_rfc3339();
            let entry = ProjectScheduleSourceEntry {
                project_key: k.to_string(),
                active_source: Some(src),
                paused_source,
                updated_at_rfc3339,
                note: note.map(str::to_string),
            };
            s.insert(k.to_string(), entry);
            (true, out_acq(k, src))
        })
    }

    fn set_source_state(&self, key: &str, src: ScheduleSourceKind, pause: bool) -> anyhow::Result<bool> {
        self.mutate(key, |k, s| {
            let Some(e) = s.get_mut(k) else { return (false, false) };
            let hit = e.active_source == Some(src) || (!pause && e.paused_source == Some(src));
            if hit {
                e.active_source = None;
                e.paused_source = pause.then_some(src);
                e.updated_at_rfc3339 = Utc::now().to_rfc3339();
            }
            (hit, hit)
        })
    }

    fn mutate<T>(&self, key: &str, f: impl FnOnce(&str, &mut StoreMap) -> (bool, T)) -> anyhow::Result<T> {
        let key = key.trim();
        anyhow::ensure!(!key.is_empty(), "project_key must not be empty");
        let _g = REGISTRY_FILE_LOCK.lock();
        let mut store: StoreMap = if self.path.exists() {
            let raw = std::fs::read_to_string(&self.path)?;
            if raw.trim().is_empty() {
                StoreMap::default()
            } else {
                serde_json::from_str(&raw)?
            }
        } else {
            StoreMap::default()
        };
        let (dirty, out) = f(key, &mut store);
        if dirty {
            let parent = self
                .path
                .parent()
                .ok_or_else(|| anyhow::anyhow!("registry path lacks parent"))?;
            crate::util::create_private_dir_all(parent)?;
            let tmp = parent.join(format!(
                ".schedule-sources.json.tmp.{}.{}",
                std::process::id(),
                TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            write_private_bytes(&tmp, &serde_json::to_vec_pretty(&store)?)?;
            std::fs::rename(&tmp, &self.path)?;
        }
        Ok(out)
    }
}

pub fn build_context_diagnostics_json(
    context: ScheduleExecutionContext,
    workspace_dir: Option<&Path>,
    project_key: Option<&str>,
    required_capabilities: &[RequiredCapability],
) -> anyhow::Result<serde_json::Value> {
    let profile = capability_profile(context);
    let all_contexts: BTreeMap<_, _> = ScheduleExecutionContext::ALL
        .into_iter()
        .map(|c| (c.as_str(), capability_profile(c)))
        .collect();
    let reg = workspace_dir.map(ScheduleSourceRegistry::for_workspace);
    let key = project_key.map(str::trim).filter(|k| !k.is_empty());
    let project_entry = reg.as_ref().zip(key).map(|(r, k)| r.inspect(k)).transpose()?.flatten();
    Ok(json!({
        "context": context.as_str(),
        "summary": profile.summary_line(),
        "profile": profile,
        "allowed_capabilities": profile.allowed_capabilities(),
        "unavailable_capabilities": profile.unavailable_capabilities(),
        "requirement_check": diagnose_task_requirements(context, required_capabilities),
        "all_contexts": all_contexts,
        "project_schedule_source": project_entry,
    }))
}

fn join_caps(items: &[RequiredCapability]) -> String {
    items.iter().map(|cap| cap.as_str()).collect::<Vec<_>>().join(", ")
}

fn out_acq(k: &str, active_source: ScheduleSourceKind) -> ScheduleSourceGuardOutcome {
    ScheduleSourceGuardOutcome::Acquired {
        project_key: k.to_string(),
        active_source,
    }
}

fn out_conf(k: &str, a: ScheduleSourceKind, t: ScheduleSourceKind) -> ScheduleSourceGuardOutcome {
    ScheduleSourceGuardOutcome::Conflict {
        project_key: k.to_string(),
        active_source: a,
        attempted_source: t,
    }
}

pub(crate) fn write_private_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[path = "schedule_capability_diag_tests.rs"]
mod tests;
