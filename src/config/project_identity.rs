//! First-class project identity and workspace project registry (`<workspace_dir>/state/projects.json`).
//!
//! A single PRX runtime workspace (`workspace_dir` / `workspace_id`) may serve multiple
//! repositories or working directories over time or concurrently. Project identity
//! separates durable memories, defects, shared-context recall, and controller task claims
//! per project without conflating `workspace_id` with a project or filesystem path.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::schema::Config;
pub use super::workspace_identity::ResolveMode;

mod trust;
pub use trust::*;

/// Environment variable allowing an explicit project identity override for a process.
pub const PROJECT_ID_ENV_VAR: &str = "PRX_PROJECT_ID";

/// Marker filename stored inside a non-git project root (`<project_root>/.prx-project-id`).
pub const WORKTREE_PROJECT_ID_MARKER: &str = ".prx-project-id";

/// Marker filename stored inside a git common directory (`<git_common_dir>/prx-project-id`).
pub const GIT_COMMON_PROJECT_ID_MARKER: &str = "prx-project-id";

const MAX_SMALL_MARKER_BYTES: usize = 4096;
const MAX_REGISTRY_FILE_BYTES: usize = 1024 * 1024;
const MAX_PROJECT_ID_LEN: usize = 128;

/// How a [`ProjectIdentity`] was anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAnchorKind {
    /// Anchored to a repository's shared git common directory (shared across all git worktrees).
    GitCommonDir,
    /// Anchored to an explicit project directory (non-git working directory).
    Directory,
    /// Explicitly pinned via `PRX_PROJECT_ID` or `runtime.project_id`.
    ExplicitOverride,
}

/// Resolved project identity for an effective working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIdentity {
    pub project_id: String,
    pub anchor_kind: ProjectAnchorKind,
    pub working_dir: PathBuf,
    pub project_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_common_dir: Option<PathBuf>,
}

/// Persisted project record in `<workspace_dir>/state/projects.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRegistryEntry {
    pub project_id: String,
    pub anchor_kind: ProjectAnchorKind,
    pub canonical_anchor: PathBuf,
    pub project_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_common_dir: Option<PathBuf>,
    #[serde(default)]
    pub known_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub trust_status: ProjectTrustStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_updated_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProjectRegistryFile {
    #[serde(default = "default_registry_version")]
    version: u32,
    #[serde(default)]
    projects: BTreeMap<String, ProjectRegistryEntry>,
}

const fn default_registry_version() -> u32 {
    1
}

/// Errors returned while resolving or persisting a project identity.
#[derive(Debug, thiserror::Error)]
pub enum ProjectIdentityError {
    #[error("invalid project identifier '{value}': {reason}")]
    InvalidProjectId { value: String, reason: &'static str },

    #[error("refusing symlinked project metadata path {}", path.display())]
    SymlinkRefused { path: PathBuf },

    #[error("project metadata file {} exceeds size ceiling", path.display())]
    OversizedFile { path: PathBuf },

    #[error("I/O failure at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid JSON in {}: {source}", path.display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Validate an explicit or stored project ID (`[A-Za-z0-9._:-]`, 1..=128 chars).
pub fn validate_project_id(raw: &str) -> Result<String, ProjectIdentityError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProjectIdentityError::InvalidProjectId {
            value: raw.to_string(),
            reason: "must not be empty",
        });
    }
    if trimmed.len() > MAX_PROJECT_ID_LEN {
        return Err(ProjectIdentityError::InvalidProjectId {
            value: trimmed.to_string(),
            reason: "exceeds 128 bytes",
        });
    }
    let valid_chars = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if !valid_chars {
        return Err(ProjectIdentityError::InvalidProjectId {
            value: trimmed.to_string(),
            reason: "must contain only ASCII alphanumeric, '-', '_', '.', or ':' characters",
        });
    }
    Ok(trimmed.to_string())
}

/// Mint a deterministic initial `proj-<16hex>` identifier from an anchor path.
///
/// Once persisted into `<git_common_dir>/prx-project-id` or `<project_root>/.prx-project-id`,
/// the marker file becomes authoritative so renaming or moving the directory preserves
/// the exact `project_id`.
#[must_use]
pub fn mint_project_id_from_anchor(anchor: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-project-v1:");
    hasher.update(anchor.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(21);
    out.push_str("proj-");
    for byte in digest.iter().take(8) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Return `<workspace_dir>/state/projects.json`.
#[must_use]
pub fn registry_file_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("state").join("projects.json")
}

fn registry_lock_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("state").join("projects.lock")
}

/// List all registered projects in `<workspace_dir>/state/projects.json`.
pub fn list_registered_projects(workspace_dir: &Path) -> Result<Vec<ProjectRegistryEntry>, ProjectIdentityError> {
    let reg_path = registry_file_path(workspace_dir);
    let Some(file) = read_registry_unlocked(&reg_path)? else {
        return Ok(Vec::new());
    };
    Ok(file.projects.into_values().collect())
}

#[derive(Debug, Clone)]
struct DiscoveredAnchor {
    anchor_kind: ProjectAnchorKind,
    project_root: PathBuf,
    git_common_dir: Option<PathBuf>,
    canonical_anchor: PathBuf,
    marker_candidates: Vec<PathBuf>,
    preferred_marker: PathBuf,
}

fn normalize_path(base: &Path, raw: &Path) -> PathBuf {
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base.join(raw)
    };
    if let Ok(canon) = fs::canonicalize(&joined) {
        return canon;
    }
    let mut clean = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<Option<String>, ProjectIdentityError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ProjectIdentityError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if meta.file_type().is_symlink() {
        return Err(ProjectIdentityError::SymlinkRefused {
            path: path.to_path_buf(),
        });
    }
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let file = File::open(path).map_err(|source| ProjectIdentityError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut buf)
        .map_err(|source| ProjectIdentityError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if buf.len() > max_bytes {
        return Err(ProjectIdentityError::OversizedFile {
            path: path.to_path_buf(),
        });
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(Some(text))
}

/// Inspect `<candidate_root>/.git` (directory or git-worktree `.git` file) using pure `std::fs`
/// and resolve the repository's shared git common directory.
pub fn resolve_git_common_dir_at(candidate_root: &Path) -> Option<PathBuf> {
    let dot_git = candidate_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    if meta.file_type().is_dir() {
        let git_dir = fs::canonicalize(&dot_git).unwrap_or(dot_git);
        return Some(resolve_commondir_inside(&git_dir));
    }
    if meta.file_type().is_file() {
        let raw = read_bounded_utf8(&dot_git, MAX_SMALL_MARKER_BYTES).ok().flatten()?;
        let first_line = raw.lines().next()?.trim();
        let gitdir_raw = first_line.strip_prefix("gitdir:")?.trim();
        if gitdir_raw.is_empty() {
            return None;
        }
        let git_dir = normalize_path(candidate_root, Path::new(gitdir_raw));
        return Some(resolve_commondir_inside(&git_dir));
    }
    None
}

fn resolve_commondir_inside(git_dir: &Path) -> PathBuf {
    let commondir_file = git_dir.join("commondir");
    if let Ok(Some(raw)) = read_bounded_utf8(&commondir_file, MAX_SMALL_MARKER_BYTES) {
        let rel = raw.lines().next().unwrap_or("").trim();
        if !rel.is_empty() {
            return normalize_path(git_dir, Path::new(rel));
        }
    }
    git_dir.to_path_buf()
}

fn has_project_marker_at(dir: &Path) -> bool {
    let marker = dir.join(WORKTREE_PROJECT_ID_MARKER);
    fs::symlink_metadata(&marker).is_ok_and(|m| m.file_type().is_file())
}

/// Walk ancestors from `working_dir` to locate the nearest git repository/worktree or
/// `.prx-project-id` marker.
///
/// When `allow_ancestor_walk` is `false` (used when `runtime.workdir` is unset so ephemeral
/// test tempdirs never walk out into an unrelated parent git checkout), only `working_dir`
/// itself is inspected.
fn discover_anchor(working_dir: &Path, workspace_dir: &Path, allow_ancestor_walk: bool) -> Option<DiscoveredAnchor> {
    let start = fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());
    let stop_temp = fs::canonicalize(std::env::temp_dir()).ok();
    let stop_workspace = fs::canonicalize(workspace_dir).ok();

    let mut current: Option<&Path> = Some(start.as_path());
    let mut depth = 0usize;
    while let Some(dir) = current {
        if depth > 0 {
            if !allow_ancestor_walk {
                break;
            }
            if stop_temp.as_deref() == Some(dir) {
                break;
            }
            if stop_workspace.as_deref() == Some(dir) && start.starts_with(dir) {
                break;
            }
        }

        if let Some(common_dir) = resolve_git_common_dir_at(dir) {
            let project_root = dir.to_path_buf();
            let common_marker = common_dir.join(GIT_COMMON_PROJECT_ID_MARKER);
            let root_marker = project_root.join(WORKTREE_PROJECT_ID_MARKER);
            return Some(DiscoveredAnchor {
                anchor_kind: ProjectAnchorKind::GitCommonDir,
                project_root,
                canonical_anchor: common_dir.clone(),
                git_common_dir: Some(common_dir),
                marker_candidates: vec![common_marker.clone(), root_marker],
                preferred_marker: common_marker,
            });
        }

        if has_project_marker_at(dir) {
            let project_root = dir.to_path_buf();
            let root_marker = project_root.join(WORKTREE_PROJECT_ID_MARKER);
            return Some(DiscoveredAnchor {
                anchor_kind: ProjectAnchorKind::Directory,
                canonical_anchor: project_root.clone(),
                project_root,
                git_common_dir: None,
                marker_candidates: vec![root_marker.clone()],
                preferred_marker: root_marker,
            });
        }

        current = dir.parent();
        depth += 1;
    }

    if allow_ancestor_walk {
        // Explicit `runtime.workdir` without `.git` or existing `.prx-project-id`: anchor to `start`.
        let root_marker = start.join(WORKTREE_PROJECT_ID_MARKER);
        return Some(DiscoveredAnchor {
            anchor_kind: ProjectAnchorKind::Directory,
            canonical_anchor: start.clone(),
            project_root: start,
            git_common_dir: None,
            marker_candidates: vec![root_marker.clone()],
            preferred_marker: root_marker,
        });
    }

    None
}

fn read_marker_project_id(candidates: &[PathBuf]) -> Result<Option<String>, ProjectIdentityError> {
    for candidate in candidates {
        if let Some(raw) = read_bounded_utf8(candidate, MAX_SMALL_MARKER_BYTES)? {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return validate_project_id(trimmed).map(Some);
            }
        }
    }
    Ok(None)
}

fn write_marker_best_effort(marker_path: &Path, project_id: &str) {
    let Some(parent) = marker_path.parent() else {
        return;
    };
    if fs::symlink_metadata(parent).map_or(true, |m| m.file_type().is_symlink() || !m.file_type().is_dir()) {
        return;
    }
    if fs::symlink_metadata(marker_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let tmp_path = parent.join(format!(
        ".prx-proj-id.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(project_id.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&tmp_path, marker_path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
}

fn read_registry_unlocked(reg_path: &Path) -> Result<Option<ProjectRegistryFile>, ProjectIdentityError> {
    let Some(raw) = read_bounded_utf8(reg_path, MAX_REGISTRY_FILE_BYTES)? else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(Some(ProjectRegistryFile {
            version: 1,
            projects: BTreeMap::new(),
        }));
    }
    let parsed: ProjectRegistryFile = serde_json::from_str(&raw).map_err(|source| ProjectIdentityError::Json {
        path: reg_path.to_path_buf(),
        source,
    })?;
    Ok(Some(parsed))
}

fn with_locked_registry_mut<T, F>(workspace_dir: &Path, mutate: F) -> Result<T, ProjectIdentityError>
where
    F: FnOnce(&mut ProjectRegistryFile) -> Result<T, ProjectIdentityError>,
{
    let state_dir = workspace_dir.join("state");
    if let Ok(meta) = fs::symlink_metadata(&state_dir)
        && meta.file_type().is_symlink()
    {
        return Err(ProjectIdentityError::SymlinkRefused { path: state_dir });
    }
    crate::util::create_private_dir_all(&state_dir).map_err(|source| ProjectIdentityError::Io {
        path: state_dir.clone(),
        source,
    })?;

    let lock_path = registry_lock_path(workspace_dir);
    if fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(ProjectIdentityError::SymlinkRefused { path: lock_path });
    }
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| ProjectIdentityError::Io {
            path: lock_path.clone(),
            source,
        })?;
    lock_file.lock_exclusive().map_err(|source| ProjectIdentityError::Io {
        path: lock_path,
        source,
    })?;

    let reg_path = registry_file_path(workspace_dir);
    let mut registry = read_registry_unlocked(&reg_path)?.unwrap_or_else(|| ProjectRegistryFile {
        version: 1,
        projects: BTreeMap::new(),
    });

    let outcome = match mutate(&mut registry) {
        Ok(val) => val,
        Err(err) => {
            let _ = lock_file.unlock();
            return Err(err);
        }
    };

    let serialized = serde_json::to_vec_pretty(&registry).map_err(|source| {
        let _ = lock_file.unlock();
        ProjectIdentityError::Json {
            path: reg_path.clone(),
            source,
        }
    })?;
    let tmp_path = state_dir.join(format!(
        ".projects.json.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut tmp = opts.open(&tmp_path)?;
        tmp.write_all(&serialized)?;
        tmp.write_all(b"\n")?;
        tmp.sync_all()?;
        fs::rename(&tmp_path, &reg_path)?;
        Ok(())
    })();
    let _ = lock_file.unlock();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ProjectIdentityError::Io { path: reg_path, source });
    }
    Ok(outcome)
}

fn persist_registry_entry(
    workspace_dir: &Path,
    identity: &ProjectIdentity,
    canonical_anchor: &Path,
) -> Result<String, ProjectIdentityError> {
    with_locked_registry_mut(workspace_dir, |registry| {
        // If no marker existed yet, check whether the canonical anchor was already registered
        // under an existing project_id in this workspace.
        let resolved_id = if registry.projects.contains_key(&identity.project_id) {
            identity.project_id.clone()
        } else if let Some(existing) = registry.projects.values().find(|entry| {
            entry.canonical_anchor == canonical_anchor
                || (identity.git_common_dir.is_some() && entry.git_common_dir == identity.git_common_dir)
        }) {
            existing.project_id.clone()
        } else {
            identity.project_id.clone()
        };

        let now = Utc::now().to_rfc3339();
        let derived_name = derive_project_display_name(&identity.project_root);
        let entry = registry
            .projects
            .entry(resolved_id.clone())
            .or_insert_with(|| ProjectRegistryEntry {
                project_id: resolved_id.clone(),
                anchor_kind: identity.anchor_kind,
                canonical_anchor: canonical_anchor.to_path_buf(),
                project_root: identity.project_root.clone(),
                git_common_dir: identity.git_common_dir.clone(),
                known_roots: Vec::new(),
                display_name: Some(derived_name.clone()),
                trust_status: ProjectTrustStatus::Untrusted,
                trusted_root: None,
                trust_updated_at: None,
                created_at: now.clone(),
                updated_at: now.clone(),
            });
        entry.anchor_kind = identity.anchor_kind;
        entry.canonical_anchor = canonical_anchor.to_path_buf();
        entry.project_root.clone_from(&identity.project_root);
        entry.git_common_dir.clone_from(&identity.git_common_dir);
        if entry.display_name.as_deref().map(str::trim).is_none_or(str::is_empty) {
            entry.display_name = Some(derived_name);
        }
        entry.updated_at = now;
        if !entry.known_roots.iter().any(|p| p == &identity.project_root) {
            entry.known_roots.push(identity.project_root.clone());
        }
        Ok(resolved_id)
    })
}

fn explicit_override_project_id(config: &Config) -> Result<Option<String>, ProjectIdentityError> {
    if let Ok(raw_env) = std::env::var(PROJECT_ID_ENV_VAR) {
        let trimmed = raw_env.trim();
        if !trimmed.is_empty() {
            return validate_project_id(trimmed).map(Some);
        }
    }
    if let Some(raw_cfg) = config.runtime.project_id.as_deref() {
        let trimmed = raw_cfg.trim();
        if !trimmed.is_empty() {
            return validate_project_id(trimmed).map(Some);
        }
    }
    Ok(None)
}

/// Resolve the active [`ProjectIdentity`] for `config`, returning `None` when `config`
/// points at a bare workspace directory with neither `runtime.workdir`, `.git`,
/// `.prx-project-id`, nor an explicit project override.
pub fn resolve_for_config(config: &Config, mode: ResolveMode) -> Result<Option<ProjectIdentity>, ProjectIdentityError> {
    let working_dir = config.effective_working_dir();
    let canonical_working_dir = fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());

    if let Some(override_id) = explicit_override_project_id(config)? {
        let git_common_dir = discover_anchor(&canonical_working_dir, &config.workspace_dir, true)
            .and_then(|anchor| anchor.git_common_dir);
        let identity = ProjectIdentity {
            project_id: override_id,
            anchor_kind: ProjectAnchorKind::ExplicitOverride,
            working_dir: canonical_working_dir.clone(),
            project_root: canonical_working_dir.clone(),
            git_common_dir,
        };
        if matches!(mode, ResolveMode::Write) && config.workspace_dir.exists() {
            let _ = persist_registry_entry(&config.workspace_dir, &identity, &canonical_working_dir);
        }
        return Ok(Some(identity));
    }

    let allow_ancestor_walk = config.runtime.workdir.is_some();
    let Some(anchor) = discover_anchor(&canonical_working_dir, &config.workspace_dir, allow_ancestor_walk) else {
        return Ok(None);
    };

    let marker_id = read_marker_project_id(&anchor.marker_candidates)?;
    let registry_id = if marker_id.is_none() {
        read_registry_unlocked(&registry_file_path(&config.workspace_dir))?.and_then(|reg| {
            reg.projects
                .values()
                .find(|entry| {
                    entry.canonical_anchor == anchor.canonical_anchor
                        || (anchor.git_common_dir.is_some() && entry.git_common_dir == anchor.git_common_dir)
                })
                .map(|entry| entry.project_id.clone())
        })
    } else {
        None
    };

    let candidate_id = marker_id
        .clone()
        .or(registry_id)
        .unwrap_or_else(|| mint_project_id_from_anchor(&anchor.canonical_anchor));

    let mut identity = ProjectIdentity {
        project_id: candidate_id,
        anchor_kind: anchor.anchor_kind,
        working_dir: canonical_working_dir,
        project_root: anchor.project_root.clone(),
        git_common_dir: anchor.git_common_dir.clone(),
    };

    if matches!(mode, ResolveMode::Write) {
        if config.workspace_dir.exists()
            && let Ok(persisted_id) = persist_registry_entry(&config.workspace_dir, &identity, &anchor.canonical_anchor)
        {
            identity.project_id = persisted_id;
        }
        if marker_id.is_none() {
            write_marker_best_effort(&anchor.preferred_marker, &identity.project_id);
        }
    }

    Ok(Some(identity))
}

impl Config {
    /// Return the effective project working directory (`runtime.workdir` when set, else `workspace_dir`).
    #[must_use]
    pub fn effective_working_dir(&self) -> &Path {
        self.runtime.workdir.as_deref().unwrap_or(&self.workspace_dir)
    }

    /// Whether this configuration runs a read-only inspection session on an
    /// untrusted external project (`ProjectSessionAccess::ReadOnly`).
    #[must_use]
    pub fn is_read_only_external_project(&self) -> bool {
        matches!(
            self.runtime_project_context.as_ref().map(|ctx| ctx.access),
            Some(ProjectSessionAccess::ReadOnly)
        )
    }

    /// Whether this configuration runs against an external project (`Trusted` or `ReadOnly`)
    /// rather than the personal PRX workspace.
    #[must_use]
    pub fn is_external_project_session(&self) -> bool {
        matches!(
            self.runtime_project_context.as_ref().map(|ctx| ctx.access),
            Some(ProjectSessionAccess::Trusted | ProjectSessionAccess::ReadOnly)
        )
    }

    /// Return the active `project_id` (`Some("proj-...")`) when bound to a repository, explicit
    /// `runtime.workdir`, `.prx-project-id` marker, or explicit override; `None` for bare
    /// unanchored workspace directories or read-only untrusted external project sessions.
    #[must_use]
    pub fn active_project_id(&self) -> Option<String> {
        if let Some(ctx) = self.runtime_project_context.as_ref() {
            match ctx.access {
                ProjectSessionAccess::PersonalWorkspace | ProjectSessionAccess::ReadOnly => return None,
                ProjectSessionAccess::Trusted => {
                    if let Some(pid) = ctx.project_id.as_ref().filter(|s| !s.trim().is_empty()) {
                        return Some(pid.clone());
                    }
                }
            }
        }
        if let Ok(Some(override_id)) = explicit_override_project_id(self) {
            return Some(override_id);
        }
        if let Some(existing) = self.active_project_id.as_ref().filter(|s| !s.trim().is_empty()) {
            return Some(existing.clone());
        }
        let mode = if self.workspace_dir.exists() {
            ResolveMode::Write
        } else {
            ResolveMode::ReadOnly
        };
        resolve_for_config(self, mode)
            .ok()
            .flatten()
            .map(|identity| identity.project_id)
    }

    /// Resolve full [`ProjectIdentity`] metadata for this configuration.
    pub fn project_identity(&self, mode: ResolveMode) -> Result<Option<ProjectIdentity>, ProjectIdentityError> {
        resolve_for_config(self, mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn bare_tempdir_without_workdir_or_git_leaves_active_project_id_none() {
        let tmp = TempDir::new().expect("test: tempdir");
        let cfg = Config {
            workspace_dir: tmp.path().to_path_buf(),
            ..Config::default()
        };
        assert_eq!(
            cfg.active_project_id(),
            None,
            "ephemeral non-git workspace without runtime.workdir must keep active_project_id == None"
        );
    }

    #[test]
    fn git_worktrees_share_project_id_while_sibling_repos_stay_distinct() {
        let tmp = TempDir::new().expect("test: tempdir");
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).expect("test: create ws");

        let repo_a = tmp.path().join("repo-a");
        let repo_a_git = repo_a.join(".git");
        let repo_a_wt_git = repo_a_git.join("worktrees").join("lane-1");
        fs::create_dir_all(&repo_a_wt_git).expect("test: create worktree gitdir");
        fs::write(repo_a_wt_git.join("commondir"), "../..\n").expect("test: write commondir");

        let lane_1 = tmp.path().join("worktrees").join("lane-1");
        fs::create_dir_all(lane_1.join("src")).expect("test: create lane-1/src");
        fs::write(lane_1.join(".git"), format!("gitdir: {}\n", repo_a_wt_git.display()))
            .expect("test: write .git file");

        let repo_b = tmp.path().join("repo-b");
        fs::create_dir_all(repo_b.join(".git")).expect("test: create repo-b/.git");

        let mut cfg_main = Config {
            workspace_dir: ws.clone(),
            ..Config::default()
        };
        cfg_main.runtime.workdir = Some(repo_a);

        let mut cfg_wt = Config {
            workspace_dir: ws.clone(),
            ..Config::default()
        };
        cfg_wt.runtime.workdir = Some(lane_1.join("src"));

        let mut cfg_b = Config {
            workspace_dir: ws.clone(),
            ..Config::default()
        };
        cfg_b.runtime.workdir = Some(repo_b);

        let id_main = cfg_main.active_project_id().expect("test: repo_a project_id");
        let id_wt = cfg_wt.active_project_id().expect("test: worktree project_id");
        let id_b = cfg_b.active_project_id().expect("test: repo_b project_id");

        assert_eq!(
            id_main, id_wt,
            "primary checkout and linked git worktree subdir must resolve to the same project_id"
        );
        assert_ne!(
            id_main, id_b,
            "distinct git repositories under one umbrella must get distinct project_ids"
        );

        let registered = list_registered_projects(&ws).expect("test: list projects");
        assert_eq!(registered.len(), 2, "registry must hold two distinct projects");
    }

    #[test]
    fn renaming_project_directory_preserves_project_id() {
        let tmp = TempDir::new().expect("test: tempdir");
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).expect("test: create ws");

        let original_dir = tmp.path().join("project-alpha");
        fs::create_dir_all(&original_dir).expect("test: create project-alpha");

        let mut cfg1 = Config {
            workspace_dir: ws.clone(),
            ..Config::default()
        };
        cfg1.runtime.workdir = Some(original_dir.clone());
        let id_before = cfg1.active_project_id().expect("test: initial project_id");

        let renamed_dir = tmp.path().join("project-alpha-renamed");
        fs::rename(&original_dir, &renamed_dir).expect("test: rename project directory");

        let mut cfg2 = Config {
            workspace_dir: ws.clone(),
            ..Config::default()
        };
        cfg2.runtime.workdir = Some(renamed_dir.clone());
        let id_after = cfg2.active_project_id().expect("test: renamed project_id");

        assert_eq!(
            id_before, id_after,
            "moving/renaming a project directory must preserve its exact project_id"
        );
        let registered = list_registered_projects(&ws).expect("test: read registry");
        let entry = registered
            .iter()
            .find(|e| e.project_id == id_before)
            .expect("test: entry exists");
        assert_eq!(
            entry.project_root,
            fs::canonicalize(&renamed_dir).expect("test: canonical renamed_dir"),
            "registry must update project_root to the renamed location"
        );
    }
}
