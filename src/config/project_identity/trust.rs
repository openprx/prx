//! External project discovery, trust evaluation, confirmation, and revocation
//! over `<workspace_dir>/state/projects.json`.
//!
//! All project trust metadata lives inside the existing `state/projects.json`
//! registry — no parallel registry file is created and legacy entries without
//! `trust_status` deserialize safely as [`ProjectTrustStatus::Untrusted`]
//! ([`EffectiveProjectTrust::LegacyUnconfirmed`], never presumed trusted).

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::{
    Config, DiscoveredAnchor, GIT_COMMON_PROJECT_ID_MARKER, ProjectAnchorKind, ProjectIdentityError,
    ProjectRegistryEntry, WORKTREE_PROJECT_ID_MARKER, has_project_marker_at, mint_project_id_from_anchor,
    normalize_path, read_marker_project_id, read_registry_unlocked, registry_file_path, resolve_git_common_dir_at,
    with_locked_registry_mut, write_marker_best_effort,
};

/// Persisted operator trust decision stored on a [`ProjectRegistryEntry`].
///
/// Legacy entries missing `trust_status` default to [`Self::Untrusted`] so an
/// unconfirmed historical registration is never treated as trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTrustStatus {
    #[default]
    Untrusted,
    Trusted,
}

impl ProjectTrustStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::Trusted => "trusted",
        }
    }
}

/// Effective trust posture evaluated for a discovered or registered project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectiveProjectTrust {
    /// Confirmed trusted at this exact canonical `project_root`.
    Trusted,
    /// Brand-new external directory or repository not yet in `state/projects.json`.
    UntrustedNew,
    /// Existing `state/projects.json` entry lacking an explicit trust decision.
    LegacyUnconfirmed,
    /// Previously trusted (or explicitly marked) entry whose trust was revoked.
    Revoked,
    /// Previously trusted entry opened from a different canonical root path
    /// (for example after moving/renaming the project directory or opening a
    /// distinct git worktree root that has not yet been confirmed).
    PathChanged { previous_trusted_root: PathBuf },
}

impl EffectiveProjectTrust {
    #[must_use]
    pub const fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }

    #[must_use]
    pub const fn status_slug(&self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::UntrustedNew => "untrusted",
            Self::LegacyUnconfirmed => "unconfirmed",
            Self::Revoked => "revoked",
            Self::PathChanged { .. } => "path-changed",
        }
    }
}

/// Active runtime project access mode selected for an interactive `prx chat` session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSessionAccess {
    PersonalWorkspace,
    Trusted,
    ReadOnly,
}

impl ProjectSessionAccess {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PersonalWorkspace => "personal",
            Self::Trusted => "trusted",
            Self::ReadOnly => "read-only",
        }
    }
}

/// In-memory project context bound to a `prx chat` session after passing the
/// startup project gate (or `/project switch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProjectContext {
    pub project_id: Option<String>,
    pub project_name: String,
    pub project_root: PathBuf,
    pub access: ProjectSessionAccess,
    pub is_existing: bool,
}

/// Read-only discovery result for an external project directory or repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredExternalProject {
    pub project_id: String,
    pub project_name: String,
    pub anchor_kind: ProjectAnchorKind,
    pub canonical_anchor: PathBuf,
    pub project_root: PathBuf,
    pub launched_from: PathBuf,
    pub git_common_dir: Option<PathBuf>,
    pub is_existing_project: bool,
    pub effective_trust: EffectiveProjectTrust,
    preferred_marker: PathBuf,
}

impl DiscoveredExternalProject {
    #[must_use]
    pub fn preferred_marker_path(&self) -> &Path {
        &self.preferred_marker
    }
}

/// Outcome of probing `prx chat` startup paths before any disk write or prompt build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatProjectResolution {
    /// Running inside the personal PRX workspace, config directory, or an
    /// unanchored `$HOME` directory — preserve existing personal-workspace behavior.
    PersonalWorkspace,
    /// Running against an external repository or external directory.
    External(DiscoveredExternalProject),
}

/// Derive a clean human-facing project display name from a canonical project root.
#[must_use]
pub fn derive_project_display_name(project_root: &Path) -> String {
    project_root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("project")
        .to_string()
}

fn canonical_or_clean(path: &Path, base: Option<&Path>) -> PathBuf {
    let fallback_base = base.unwrap_or_else(|| Path::new("."));
    normalize_path(fallback_base, path)
}

fn has_git_or_marker_at(dir: &Path) -> bool {
    resolve_git_common_dir_at(dir).is_some() || has_project_marker_at(dir)
}

/// Evaluate effective trust for a discovered `project_root` against an optional
/// matching `state/projects.json` entry.
#[must_use]
pub fn evaluate_entry_trust_at_root(
    entry: Option<&ProjectRegistryEntry>,
    project_root: &Path,
) -> EffectiveProjectTrust {
    let Some(entry) = entry else {
        return EffectiveProjectTrust::UntrustedNew;
    };
    match entry.trust_status {
        ProjectTrustStatus::Trusted => match entry.trusted_root.as_deref() {
            Some(trusted_root) if trusted_root == project_root => EffectiveProjectTrust::Trusted,
            Some(previous) => EffectiveProjectTrust::PathChanged {
                previous_trusted_root: previous.to_path_buf(),
            },
            None => EffectiveProjectTrust::PathChanged {
                previous_trusted_root: entry.project_root.clone(),
            },
        },
        ProjectTrustStatus::Untrusted => {
            if entry.trust_updated_at.is_some() {
                EffectiveProjectTrust::Revoked
            } else {
                EffectiveProjectTrust::LegacyUnconfirmed
            }
        }
    }
}

/// Evaluate effective trust for a stored [`ProjectRegistryEntry`] when rendering
/// `/project list` or `prx project list` without an active target directory.
#[must_use]
pub fn evaluate_stored_entry_trust(entry: &ProjectRegistryEntry) -> EffectiveProjectTrust {
    match entry.trust_status {
        ProjectTrustStatus::Trusted => {
            let Some(trusted_root) = entry.trusted_root.as_ref() else {
                return EffectiveProjectTrust::PathChanged {
                    previous_trusted_root: entry.project_root.clone(),
                };
            };
            let Ok(canon_trusted) = fs::canonicalize(trusted_root) else {
                return EffectiveProjectTrust::PathChanged {
                    previous_trusted_root: trusted_root.clone(),
                };
            };
            let canon_project = fs::canonicalize(&entry.project_root).unwrap_or_else(|_| entry.project_root.clone());
            if &canon_trusted == trusted_root && canon_project == *trusted_root {
                EffectiveProjectTrust::Trusted
            } else {
                EffectiveProjectTrust::PathChanged {
                    previous_trusted_root: trusted_root.clone(),
                }
            }
        }
        ProjectTrustStatus::Untrusted => {
            if entry.trust_updated_at.is_some() {
                EffectiveProjectTrust::Revoked
            } else {
                EffectiveProjectTrust::LegacyUnconfirmed
            }
        }
    }
}

fn discover_external_anchor(target_dir: &Path, workspace_dir: &Path, home_dir: Option<&Path>) -> DiscoveredAnchor {
    let start = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let stop_temp = fs::canonicalize(std::env::temp_dir()).ok();
    let stop_workspace = fs::canonicalize(workspace_dir).ok();
    let stop_home = home_dir.and_then(|h| fs::canonicalize(h).ok());

    let mut current: Option<&Path> = Some(start.as_path());
    let mut depth = 0usize;
    while let Some(dir) = current {
        if depth > 0 {
            if dir.parent().is_none() {
                break;
            }
            if stop_temp.as_deref() == Some(dir) {
                break;
            }
            if stop_workspace.as_deref() == Some(dir) {
                break;
            }
            if stop_home.as_deref() == Some(dir) {
                break;
            }
        }

        if let Some(common_dir) = resolve_git_common_dir_at(dir) {
            let project_root = dir.to_path_buf();
            let common_marker = common_dir.join(GIT_COMMON_PROJECT_ID_MARKER);
            let root_marker = project_root.join(WORKTREE_PROJECT_ID_MARKER);
            return DiscoveredAnchor {
                anchor_kind: ProjectAnchorKind::GitCommonDir,
                project_root,
                canonical_anchor: common_dir.clone(),
                git_common_dir: Some(common_dir),
                marker_candidates: vec![common_marker.clone(), root_marker],
                preferred_marker: common_marker,
            };
        }

        if has_project_marker_at(dir) {
            let project_root = dir.to_path_buf();
            let root_marker = project_root.join(WORKTREE_PROJECT_ID_MARKER);
            return DiscoveredAnchor {
                anchor_kind: ProjectAnchorKind::Directory,
                canonical_anchor: project_root.clone(),
                project_root,
                git_common_dir: None,
                marker_candidates: vec![root_marker.clone()],
                preferred_marker: root_marker,
            };
        }

        current = dir.parent();
        depth += 1;
    }

    let root_marker = start.join(WORKTREE_PROJECT_ID_MARKER);
    DiscoveredAnchor {
        anchor_kind: ProjectAnchorKind::Directory,
        canonical_anchor: start.clone(),
        project_root: start,
        git_common_dir: None,
        marker_candidates: vec![root_marker.clone()],
        preferred_marker: root_marker,
    }
}

/// Strictly read-only discovery of an external project rooted at or above `target_dir`.
///
/// Performs zero disk writes (`state/projects.json` and `.prx-project-id` are
/// never created or modified here).
pub fn discover_external_project_at(
    workspace_dir: &Path,
    target_dir: &Path,
    home_dir: Option<&Path>,
) -> Result<DiscoveredExternalProject, ProjectIdentityError> {
    let launched_from = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    let anchor = discover_external_anchor(&launched_from, workspace_dir, home_dir);
    let marker_id = read_marker_project_id(&anchor.marker_candidates)?;
    let registry = read_registry_unlocked(&registry_file_path(workspace_dir))?;

    let matched_entry: Option<&ProjectRegistryEntry> = registry.as_ref().and_then(|reg| {
        if let Some(ref mid) = marker_id
            && let Some(by_id) = reg.projects.get(mid)
        {
            return Some(by_id);
        }
        reg.projects.values().find(|entry| {
            entry.canonical_anchor == anchor.canonical_anchor
                || (anchor.git_common_dir.is_some() && entry.git_common_dir == anchor.git_common_dir)
                || entry.project_root == anchor.project_root
                || entry.trusted_root.as_deref() == Some(anchor.project_root.as_path())
        })
    });

    let project_id = matched_entry
        .map(|entry| entry.project_id.clone())
        .or_else(|| marker_id.clone())
        .unwrap_or_else(|| mint_project_id_from_anchor(&anchor.canonical_anchor));

    let project_name = matched_entry
        .and_then(|entry| entry.display_name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_project_display_name(&anchor.project_root));

    let is_existing_project = matched_entry.is_some() || marker_id.is_some();
    let effective_trust = evaluate_entry_trust_at_root(matched_entry, &anchor.project_root);

    Ok(DiscoveredExternalProject {
        project_id,
        project_name,
        anchor_kind: anchor.anchor_kind,
        canonical_anchor: anchor.canonical_anchor,
        project_root: anchor.project_root,
        launched_from,
        git_common_dir: anchor.git_common_dir,
        is_existing_project,
        effective_trust,
        preferred_marker: anchor.preferred_marker,
    })
}

/// Probe `prx chat` startup paths strictly read-only to classify the target as
/// [`ChatProjectResolution::PersonalWorkspace`] or [`ChatProjectResolution::External`].
pub fn discover_chat_project_candidate(
    config: &Config,
    explicit_workdir: Option<&Path>,
    current_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Result<ChatProjectResolution, ProjectIdentityError> {
    let canon_workspace = canonical_or_clean(&config.workspace_dir, current_dir);
    let canon_config_dir = config
        .config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| canonical_or_clean(p, current_dir));
    let canon_home = home_dir.map(|h| canonical_or_clean(h, current_dir));

    if let Some(raw_workdir) = explicit_workdir.or(config.runtime.workdir.as_deref()) {
        let target = canonical_or_clean(raw_workdir, current_dir);
        if target == canon_workspace && !has_git_or_marker_at(&target) {
            return Ok(ChatProjectResolution::PersonalWorkspace);
        }
        return discover_external_project_at(&canon_workspace, &target, canon_home.as_deref())
            .map(ChatProjectResolution::External);
    }

    let Some(raw_cwd) = current_dir else {
        return Ok(ChatProjectResolution::PersonalWorkspace);
    };
    let cwd = canonical_or_clean(raw_cwd, None);

    if cwd.starts_with(&canon_workspace) {
        return Ok(ChatProjectResolution::PersonalWorkspace);
    }
    if canon_config_dir.as_deref() == Some(cwd.as_path()) {
        return Ok(ChatProjectResolution::PersonalWorkspace);
    }
    if canon_home.as_deref() == Some(cwd.as_path()) && !has_git_or_marker_at(&cwd) {
        return Ok(ChatProjectResolution::PersonalWorkspace);
    }
    if cwd.parent().is_none() && !has_git_or_marker_at(&cwd) {
        return Ok(ChatProjectResolution::PersonalWorkspace);
    }

    discover_external_project_at(&canon_workspace, &cwd, canon_home.as_deref()).map(ChatProjectResolution::External)
}

/// Persist an explicit operator trust confirmation for `project` in
/// `<workspace_dir>/state/projects.json` and write the project ID marker file.
pub fn confirm_project_trust(
    workspace_dir: &Path,
    project: &DiscoveredExternalProject,
) -> Result<ProjectRegistryEntry, ProjectIdentityError> {
    let entry = with_locked_registry_mut(workspace_dir, |registry| {
        let resolved_id = if registry.projects.contains_key(&project.project_id) {
            project.project_id.clone()
        } else if let Some(existing) = registry.projects.values().find(|entry| {
            entry.canonical_anchor == project.canonical_anchor
                || (project.git_common_dir.is_some() && entry.git_common_dir == project.git_common_dir)
                || entry.project_root == project.project_root
        }) {
            existing.project_id.clone()
        } else {
            project.project_id.clone()
        };

        let now = Utc::now().to_rfc3339();
        let display_name = derive_project_display_name(&project.project_root);
        let record = registry
            .projects
            .entry(resolved_id.clone())
            .or_insert_with(|| ProjectRegistryEntry {
                project_id: resolved_id.clone(),
                anchor_kind: project.anchor_kind,
                canonical_anchor: project.canonical_anchor.clone(),
                project_root: project.project_root.clone(),
                git_common_dir: project.git_common_dir.clone(),
                known_roots: Vec::new(),
                display_name: Some(display_name.clone()),
                trust_status: ProjectTrustStatus::Trusted,
                trusted_root: Some(project.project_root.clone()),
                trust_updated_at: Some(now.clone()),
                created_at: now.clone(),
                updated_at: now.clone(),
            });

        record.anchor_kind = project.anchor_kind;
        record.canonical_anchor.clone_from(&project.canonical_anchor);
        record.project_root.clone_from(&project.project_root);
        record.git_common_dir.clone_from(&project.git_common_dir);
        if record.display_name.as_deref().map(str::trim).is_none_or(str::is_empty)
            || record.display_name.as_deref() != Some(display_name.as_str())
        {
            record.display_name = Some(display_name);
        }
        record.trust_status = ProjectTrustStatus::Trusted;
        record.trusted_root = Some(project.project_root.clone());
        record.trust_updated_at = Some(now.clone());
        record.updated_at = now;
        if !record.known_roots.iter().any(|p| p == &project.project_root) {
            record.known_roots.push(project.project_root.clone());
        }
        Ok(record.clone())
    })?;

    write_marker_best_effort(&project.preferred_marker, &entry.project_id);
    Ok(entry)
}

fn match_entry_key_by_selector(
    projects: &std::collections::BTreeMap<String, ProjectRegistryEntry>,
    workspace_dir: &Path,
    selector: &str,
    base_dir: Option<&Path>,
) -> Option<String> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return None;
    }
    if projects.contains_key(trimmed) {
        return Some(trimmed.to_string());
    }
    let candidate_path = canonical_or_clean(Path::new(trimmed), base_dir);
    if let Some(found) = projects.values().find(|entry| {
        entry.project_root == candidate_path
            || entry.trusted_root.as_deref() == Some(candidate_path.as_path())
            || entry.canonical_anchor == candidate_path
            || entry.known_roots.iter().any(|root| root == &candidate_path)
    }) {
        return Some(found.project_id.clone());
    }
    if candidate_path.exists() {
        let anchor = discover_external_anchor(&candidate_path, workspace_dir, None);
        if let Ok(Some(marker_id)) = read_marker_project_id(&anchor.marker_candidates)
            && projects.contains_key(&marker_id)
        {
            return Some(marker_id);
        }
        if let Some(found) = projects.values().find(|entry| {
            entry.canonical_anchor == anchor.canonical_anchor
                || (anchor.git_common_dir.is_some() && entry.git_common_dir == anchor.git_common_dir)
                || entry.project_root == anchor.project_root
                || entry.trusted_root.as_deref() == Some(anchor.project_root.as_path())
        }) {
            return Some(found.project_id.clone());
        }
    }
    None
}

/// Look up a registered project in `<workspace_dir>/state/projects.json` by
/// `project_id`, path, or discovered repository root.
pub fn find_registered_project(
    workspace_dir: &Path,
    selector: &str,
    base_dir: Option<&Path>,
) -> Result<Option<ProjectRegistryEntry>, ProjectIdentityError> {
    let Some(reg) = read_registry_unlocked(&registry_file_path(workspace_dir))? else {
        return Ok(None);
    };
    let Some(key) = match_entry_key_by_selector(&reg.projects, workspace_dir, selector, base_dir) else {
        return Ok(None);
    };
    Ok(reg.projects.get(&key).cloned())
}

/// Revoke trust for a registered project matched by `project_id` or filesystem path.
///
/// Updates `trust_status = Untrusted`, clears `trusted_root`, and records
/// `trust_updated_at` in `state/projects.json` without deleting project memories,
/// sessions, QA/handoff files, or user repository files.
pub fn revoke_project_trust(
    workspace_dir: &Path,
    selector: &str,
    base_dir: Option<&Path>,
) -> Result<Option<ProjectRegistryEntry>, ProjectIdentityError> {
    let reg_path = registry_file_path(workspace_dir);
    if !reg_path.exists() {
        return Ok(None);
    }
    with_locked_registry_mut(workspace_dir, |registry| {
        let Some(key) = match_entry_key_by_selector(&registry.projects, workspace_dir, selector, base_dir) else {
            return Ok(None);
        };
        let Some(entry) = registry.projects.get_mut(&key) else {
            return Ok(None);
        };
        let now = Utc::now().to_rfc3339();
        entry.trust_status = ProjectTrustStatus::Untrusted;
        entry.trusted_root = None;
        entry.trust_updated_at = Some(now.clone());
        entry.updated_at = now;
        Ok(Some(entry.clone()))
    })
}
