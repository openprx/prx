//! Workspace and community skill catalog assembly, staged installation, and CLI command routing.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use crate::security::git_launch::{GitScope, git_command};
use anyhow::{Context, Result as AnyResult, bail};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

pub(crate) mod agent_selection;
mod catalog_stamp;
mod community_sync;
pub mod diagnose;
pub mod discovery;
mod edit;
mod publication;
pub mod repair;
pub use community_sync::sync_community_skill_repositories;
pub use edit::edit_installed_skill;
pub(crate) use publication::publish_staged_skill_inactive;
pub mod lifecycle;
mod lifecycle_cli;
pub mod lifecycle_runtime;

const OPEN_SKILLS_SYNC_MARKER: &str = ".openprx-open-skills-sync";
const OPENCLAW_SKILLS_SYNC_MARKER: &str = ".openprx-openclaw-skills-sync";

const MAX_SKILLS: usize = 256;
const MAX_CATALOGS: usize = 64;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_SKILL_FRONTMATTER_BYTES: u64 = 8 * 1024;
const MAX_DESCRIPTION_BYTES: usize = 1024;
#[cfg(test)]
const MAX_INSTRUCTION_BYTES: usize = 16 * 1024;
const MAX_SKILLS_PROMPT_BYTES: usize = 64 * 1024;
const UNTRUSTED_ORIGIN_MARKER: &str = ".openprx-untrusted-origin.json";
const DISABLED_SKILL_MARKER: &str = ".openprx-disabled";

const DEFAULT_MANIFEST_VERSION: &str = "0.1.0";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CatalogKey {
    workspace_dir: PathBuf,
    open_skills_dir: Option<PathBuf>,
    openclaw_skills_dir: Option<PathBuf>,
}

static SKILL_CATALOGS: LazyLock<Mutex<HashMap<CatalogKey, (u64, Arc<Vec<Skill>>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

mod definitions {
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;
    use std::path::PathBuf;

    type Text = String;
    type OptText = Option<String>;
    type OptPath = Option<PathBuf>;

    fn fallback_skill_version() -> Text {
        String::from(super::DEFAULT_MANIFEST_VERSION)
    }

    /// Executable tool entry declared inside a `SKILL.toml` manifest.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct DeclaredSkillTool {
        pub name: Text,
        pub description: Text,
        /// Execution transport (`"shell"`, `"http"`, or `"script"`).
        pub kind: Text,
        /// Shell command string, target URL, or script entrypoint.
        pub command: Text,
        #[serde(default = "Default::default")]
        pub args: HashMap<Text, Text>,
    }

    /// Catalog descriptor for an installed or community-synchronized skill.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct SkillDescriptor {
        pub name: Text,
        pub description: Text,
        pub version: Text,
        #[serde(default = "Default::default")]
        pub author: OptText,
        #[serde(default = "Default::default")]
        pub tags: Vec<Text>,
        #[serde(default = "Default::default")]
        pub tools: Vec<DeclaredSkillTool>,
        #[serde(default = "Default::default")]
        pub prompts: Vec<Text>,
        #[serde(skip_serializing, skip_deserializing)]
        pub location: OptPath,
    }

    /// Metadata available to capability discovery before a skill is selected.
    /// Instruction bytes are loaded only through `skill_read`.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    pub(crate) struct CatalogSkillMetadata {
        pub name: Text,
        pub description: Text,
        pub location: PathBuf,
        pub frontmatter_sha: [u8; 32],
    }

    /// Raw `[skill]` table and `[[tools]]` list deserialized from `SKILL.toml`.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub(crate) struct ParsedTomlManifest {
        pub(crate) skill: ParsedTomlHeader,
        #[serde(default = "Default::default")]
        pub(crate) tools: Vec<DeclaredSkillTool>,
    }

    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub(crate) struct ParsedTomlHeader {
        pub(crate) name: Text,
        pub(crate) description: Text,
        #[serde(default = "fallback_skill_version")]
        pub(crate) version: Text,
        #[serde(default = "Default::default")]
        pub(crate) author: OptText,
        #[serde(default = "Default::default")]
        pub(crate) tags: Vec<Text>,
    }
}

pub(crate) use definitions::{CatalogSkillMetadata as SkillMetadata, ParsedTomlManifest as SkillManifest};
pub use definitions::{DeclaredSkillTool as SkillTool, SkillDescriptor as Skill};

type SkillList = Vec<Skill>;

pub(crate) fn catalog_skill_binding_digest(metadata: &SkillMetadata) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let location = metadata.location.to_string_lossy();
    for part in [metadata.name.as_bytes(), location.as_bytes(), &metadata.frontmatter_sha] {
        hasher.update(part.len().to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Read at most the frontmatter window of one installed skill. A large body
/// cannot enter the discovery catalog or a decision request through this path.
pub(crate) fn load_skill_metadata(manifest_file: &Path, fallback_name: &str) -> AnyResult<SkillMetadata> {
    use sha2::{Digest, Sha256};

    if std::fs::symlink_metadata(manifest_file)?.file_type().is_symlink() {
        bail!("skill metadata path is a symlink");
    }
    let mut bytes = Vec::new();
    File::open(manifest_file)?
        .take(MAX_SKILL_FRONTMATTER_BYTES)
        .read_to_end(&mut bytes)?;
    let prefix = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => std::str::from_utf8(
            bytes
                .get(..error.valid_up_to())
                .context("invalid skill metadata boundary")?,
        )?,
        Err(error) => return Err(error.into()),
    };
    let metadata_text = if prefix.starts_with("---\n") {
        let closing = prefix
            .strip_prefix("---\n")
            .context("skill metadata has no frontmatter start")?
            .find("\n---")
            .context("skill frontmatter exceeds the metadata window or has no closing marker")?;
        prefix
            .get(..4 + closing + 4)
            .context("invalid skill frontmatter boundary")?
    } else {
        prefix.split("\n\n").next().unwrap_or(prefix)
    };
    let (resolved_name, resolved_desc) = parse_skill_frontmatter(metadata_text)
        .unwrap_or_else(|| (fallback_name.to_owned(), first_prose_summary_line(metadata_text)));
    Ok(SkillMetadata {
        name: bounded_text(&resolved_name, MAX_DESCRIPTION_BYTES),
        description: bounded_text(&resolved_desc, MAX_DESCRIPTION_BYTES),
        location: manifest_file.to_path_buf(),
        frontmatter_sha: Sha256::digest(metadata_text.as_bytes()).into(),
    })
}

/// A metadata-only discovery snapshot with the same community/workspace
/// precedence as the normal Skill catalog. No `SKILL.md` instruction body is
/// loaded while collecting this snapshot.
pub(crate) fn catalog_skill_metadata(workspace_dir: &Path, config: &crate::config::Config) -> Vec<SkillMetadata> {
    let mut discovered = BTreeMap::<String, SkillMetadata>::new();
    if let Some(root) = resolve_open_skills_dir(config.skills.open_skills_dir.as_deref()) {
        for entry in sorted_directory_entries(&root).unwrap_or_default() {
            let candidate = entry.path();
            if !candidate.is_file() || !candidate.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
                continue;
            }
            let Some(stem) = candidate.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.eq_ignore_ascii_case("README") {
                continue;
            }
            if let Ok(mut metadata) = load_skill_metadata(&candidate, stem) {
                metadata.name = stem.to_owned();
                discovered.insert(metadata.name.to_lowercase(), metadata);
            }
        }
    }
    if let Some(root) = resolve_openclaw_skills_dir(config.skills.openclaw_skills_dir.as_deref()) {
        collect_directory_skill_metadata(&root.join("skills"), &mut discovered, false);
    }
    let workspace_root = skills_dir(workspace_dir);
    let mut workspace = BTreeMap::<String, SkillMetadata>::new();
    collect_directory_skill_metadata(&workspace_root, &mut workspace, true);
    let disabled: BTreeSet<_> = sorted_directory_entries(&workspace_root.join(DISABLED_SKILL_MARKER))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_lowercase))
        .collect();
    workspace.retain(|name, metadata| {
        !disabled.contains(name)
            && !metadata
                .location
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .is_some_and(|directory| disabled.contains(&directory.to_lowercase()))
    });
    let workspace_names = workspace.keys().cloned().collect::<BTreeSet<_>>();
    discovered.extend(workspace);
    for name in &disabled {
        discovered.remove(name);
    }
    let mut admitted = workspace_names.into_iter().take(MAX_SKILLS).collect::<BTreeSet<_>>();
    for name in discovered.keys() {
        if admitted.len() >= MAX_SKILLS {
            break;
        }
        admitted.insert(name.clone());
    }
    discovered
        .into_iter()
        .filter_map(|(name, metadata)| admitted.contains(&name).then_some(metadata))
        .collect()
}

/// `follow_links` is true only for the workspace root, whose linked entries the
/// user installed on purpose; a community checkout's symlinks are never followed.
fn collect_directory_skill_metadata(root: &Path, discovered: &mut BTreeMap<String, SkillMetadata>, follow_links: bool) {
    use sha2::Digest;

    for entry in sorted_directory_entries(root).unwrap_or_default() {
        let entry_dir = entry.path();
        if (!follow_links && entry.file_type().is_ok_and(|kind| kind.is_symlink())) || !entry_dir.is_dir() {
            continue;
        }
        let Some(fallback_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let toml_manifest = entry_dir.join("SKILL.toml");
        let markdown_doc = entry_dir.join("SKILL.md");
        let metadata = if toml_manifest.is_file() {
            load_skill_toml(&toml_manifest).ok().map(|skill| SkillMetadata {
                frontmatter_sha: sha2::Sha256::digest(format!("{}\0{}", skill.name, skill.description).as_bytes())
                    .into(),
                name: skill.name,
                description: skill.description,
                location: toml_manifest,
            })
        } else if markdown_doc.is_file() {
            load_skill_metadata(&markdown_doc, &fallback_name).ok()
        } else {
            None
        };
        if let Some(metadata) = metadata {
            discovered.insert(metadata.name.to_lowercase(), metadata);
        }
    }
}

/// Loads active skills for `workspace_root` using default community directory fallbacks.
pub fn r#load_skills(workspace_root: &Path) -> SkillList {
    load_skills_with_open_skills_config(workspace_root, None, None)
}

/// Loads and caches the skill catalog snapshot for `workspace_root` and `runtime_cfg`.
pub fn r#load_skills_with_config(workspace_root: &Path, runtime_cfg: &crate::config::Config) -> SkillList {
    let open_override = runtime_cfg.skills.open_skills_dir.as_deref();
    let claw_override = runtime_cfg.skills.openclaw_skills_dir.as_deref();
    let key = CatalogKey {
        workspace_dir: normalized_path(workspace_root),
        open_skills_dir: open_override.map(PathBuf::from),
        openclaw_skills_dir: claw_override.map(PathBuf::from),
    };
    let open_root = resolve_open_skills_dir(open_override);
    let openclaw_root = resolve_openclaw_skills_dir(claw_override).map(|root| root.join("skills"));
    let workspace_skills_root = skills_dir(workspace_root);
    let disabled_root = workspace_skills_root.join(DISABLED_SKILL_MARKER);
    let watched_roots: Vec<&Path> = [
        Some(&workspace_skills_root),
        Some(&disabled_root),
        open_root.as_ref(),
        openclaw_root.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::as_path)
    .collect();
    let stamp = catalog_stamp::stamp_of(&watched_roots);
    let mut catalogs = SKILL_CATALOGS.lock();
    if let Some((cached_stamp, skills)) = catalogs.get(&key)
        && *cached_stamp == stamp
    {
        return skills.as_ref().clone();
    }

    let snapshot = Arc::new(load_skills_with_open_skills_config(
        workspace_root,
        open_override,
        claw_override,
    ));
    if catalogs.len() >= MAX_CATALOGS {
        catalogs.clear();
    }
    catalogs.insert(key, (stamp, Arc::clone(&snapshot)));
    snapshot.as_ref().clone()
}

fn normalized_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Drop every cached catalog snapshot for a workspace after a control-plane mutation.
pub fn invalidate_skill_catalog(workspace_dir: &Path) {
    let canonical_ws = normalized_path(workspace_dir);
    SKILL_CATALOGS.lock().retain(|key, _| key.workspace_dir != canonical_ws);
}

fn r#load_skills_with_open_skills_config(
    workspace_root: &Path,
    open_dir_override: Option<&str>,
    openclaw_dir_override: Option<&str>,
) -> SkillList {
    let mut merged = BTreeMap::new();

    if let Some(open_root) = resolve_open_skills_dir(open_dir_override) {
        insert_skill_batch(&mut merged, scan_flat_open_skills(&open_root));
    }

    if let Some(claw_repo) = resolve_openclaw_skills_dir(openclaw_dir_override) {
        let claw_skills_dir = claw_repo.join("skills");
        insert_skill_batch(&mut merged, load_openclaw_skills_from_dir(&claw_skills_dir));
    }

    let disabled_names = disabled_workspace_skill_names(workspace_root);
    let ws_entries = scan_workspace_skill_entries(&skills_dir(workspace_root));
    let active_ws_names = ws_entries
        .iter()
        .map(|item| item.name.trim().to_ascii_lowercase())
        .filter(|lower| !disabled_names.contains(lower))
        .collect::<BTreeSet<_>>();
    insert_skill_batch(&mut merged, ws_entries);
    for disabled_key in &disabled_names {
        merged.remove(disabled_key);
    }

    let mut admitted = active_ws_names.into_iter().take(MAX_SKILLS).collect::<BTreeSet<_>>();
    for key in merged.keys() {
        if admitted.len() >= MAX_SKILLS {
            break;
        }
        admitted.insert(key.clone());
    }
    let mut output = SkillList::with_capacity(admitted.len());
    for (key, descriptor) in merged {
        if admitted.contains(&key) {
            output.push(descriptor);
        }
    }
    output
}

fn insert_skill_batch(target: &mut BTreeMap<String, Skill>, batch: SkillList) {
    for descriptor in batch {
        target.insert(descriptor.name.trim().to_ascii_lowercase(), descriptor);
    }
}

/// Load workspace-owned skills without applying enabled-state filtering.
/// Control-plane inventory surfaces use this to keep disabled skills visible.
pub fn load_installed_workspace_skills(workspace_dir: &Path) -> SkillList {
    scan_workspace_skill_entries(&skills_dir(workspace_dir))
}

fn disabled_workspace_skill_names(workspace_dir: &Path) -> BTreeSet<String> {
    let state_dir = skills_dir(workspace_dir).join(DISABLED_SKILL_MARKER);
    let Ok(entries) = sorted_directory_entries(&state_dir) else {
        return BTreeSet::new();
    };
    entries
        .into_iter()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let directory_name = entry.file_name();
            let skill_dir = skills_dir(workspace_dir).join(&directory_name);
            load_skill_from_entry_dir(&skill_dir)
                .map(|skill| skill.name.trim().to_ascii_lowercase())
                .or_else(|| directory_name.to_str().map(|name| name.trim().to_ascii_lowercase()))
        })
        .collect()
}

fn disabled_skill_marker(workspace_dir: &Path, name: &str) -> PathBuf {
    skills_dir(workspace_dir).join(DISABLED_SKILL_MARKER).join(name)
}

fn load_skill_from_entry_dir(entry_dir: &Path) -> Option<Skill> {
    let toml_manifest = entry_dir.join("SKILL.toml");
    if toml_manifest.is_file() {
        return load_skill_toml(&toml_manifest).ok();
    }
    let markdown_doc = entry_dir.join("SKILL.md");
    if markdown_doc.is_file() {
        return load_skill_md(&markdown_doc, entry_dir).ok();
    }
    None
}

fn resolve_installed_skill_path(workspace_dir: &Path, name: &str) -> AnyResult<PathBuf> {
    validate_skill_name(name)?;
    let root = skills_dir(workspace_dir);
    let direct = root.join(name);
    if load_skill_from_entry_dir(&direct).is_some() {
        return Ok(direct);
    }
    for entry in sorted_directory_entries(&root).unwrap_or_default() {
        let candidate = entry.path();
        if load_skill_from_entry_dir(&candidate).is_some_and(|skill| skill.name.eq_ignore_ascii_case(name)) {
            return Ok(candidate);
        }
    }
    for entry in sorted_directory_entries(&root).unwrap_or_default() {
        if let Some((directory_name, broken_path, _)) = diagnose::diagnose_workspace_entry(&entry)
            && directory_name.eq_ignore_ascii_case(name)
        {
            return Ok(broken_path);
        }
    }
    bail!("Skill not found: {name}")
}

fn installed_directory_name(skill_path: &Path) -> AnyResult<String> {
    let Some(os_name) = skill_path.file_name() else {
        bail!(
            "Installed skill path has no valid directory name: {}",
            skill_path.display()
        );
    };
    let Some(utf8_name) = os_name.to_str() else {
        bail!(
            "Installed skill path has no valid directory name: {}",
            skill_path.display()
        );
    };
    Ok(utf8_name.to_owned())
}

fn scan_workspace_skill_entries(catalog_dir: &Path) -> SkillList {
    let Ok(dir_entries) = sorted_directory_entries(catalog_dir) else {
        return SkillList::default();
    };

    let mut collected = SkillList::new();
    for dir_entry in dir_entries {
        let hidden = dir_entry.file_name().to_str().is_some_and(|n| n.starts_with('.'));
        let subdir = dir_entry.path();
        if !hidden
            && subdir.is_dir()
            && let Some(loaded) = load_skill_from_entry_dir(&subdir)
        {
            collected.push(loaded);
        }
    }
    collected
}

fn scan_flat_open_skills(checkout_dir: &Path) -> SkillList {
    let Ok(dir_entries) = sorted_directory_entries(checkout_dir) else {
        return SkillList::default();
    };

    let mut collected = SkillList::new();
    for dir_entry in dir_entries {
        let is_link = dir_entry.file_type().is_ok_and(|ft| ft.is_symlink());
        let file_path = dir_entry.path();
        let has_md_ext = file_path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        let is_readme_doc = std::fs::DirEntry::file_name(&dir_entry)
            .to_str()
            .is_some_and(|fname| fname.eq_ignore_ascii_case("README.md"));
        if !is_link
            && file_path.is_file()
            && has_md_ext
            && !is_readme_doc
            && let Ok(descriptor) = parse_flat_open_skill_file(&file_path)
        {
            collected.push(descriptor);
        }
    }
    collected
}

fn sorted_directory_entries(path: &Path) -> AnyResult<Vec<std::fs::DirEntry>> {
    let mut entries = std::fs::read_dir(path)?
        .filter_map(std::result::Result::ok)
        .collect::<Vec<_>>();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    Ok(entries)
}

fn non_empty_trimmed_path(raw: Option<&str>) -> Option<PathBuf> {
    let text = raw?.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn r#resolve_open_skills_dir(configured_dir: Option<&str>) -> Option<PathBuf> {
    non_empty_trimmed_path(configured_dir)
        .or_else(|| crate::config::user_home_dir().map(|home| home.join("open-skills")))
}

fn ensure_checkout_parent_dir(checkout_dir: &Path, repo_label: &str) -> bool {
    let Some(parent_dir) = checkout_dir.parent() else {
        return true;
    };
    match std::fs::create_dir_all(parent_dir) {
        Ok(()) => true,
        Err(io_err) => {
            let parent_disp = parent_dir.display();
            tracing::warn!("could not create {repo_label} parent directory {parent_disp}: {io_err}");
            false
        }
    }
}

async fn clone_open_skills_repo(checkout_dir: &Path, remote_url: &str) -> bool {
    if !ensure_checkout_parent_dir(checkout_dir, "open-skills") {
        return false;
    }

    let Ok(mut clone_cmd) = git_command(GitScope::NewRepository)
        .await
        .inspect_err(|err| tracing::warn!("could not prepare git clone for open-skills: {err}"))
    else {
        return false;
    };
    clone_cmd
        .args(["clone", "--depth", "1", "--", remote_url])
        .arg(checkout_dir);

    match crate::runtime::shell_process::run_managed_output(clone_cmd).await {
        Ok(proc_out) if proc_out.status.success() => {
            tracing::info!("cloned open-skills repository into {}", checkout_dir.display());
            true
        }
        Ok(proc_out) => {
            tracing::warn!(
                "open-skills clone exited with error: {}",
                String::from_utf8_lossy(&proc_out.stderr)
            );
            false
        }
        Err(exec_err) => {
            tracing::warn!("open-skills git clone invocation failed: {exec_err}");
            false
        }
    }
}

async fn run_ff_only_git_pull(checkout_dir: &Path, repo_label: &str) -> bool {
    let git_meta = checkout_dir.join(".git");
    if !git_meta.is_dir() && !git_meta.is_file() {
        let non_git_ready = true;
        return non_git_ready;
    }

    let Ok(mut pull_cmd) = git_command(GitScope::Repository(checkout_dir))
        .await
        .inspect_err(|err| tracing::warn!("could not prepare git pull for {repo_label}: {err}"))
    else {
        return false;
    };
    pull_cmd
        .arg("pull")
        .args(crate::security::git_launch::FETCH_SAFETY_ARGS)
        .arg("--ff-only");

    match crate::runtime::shell_process::run_managed_output(pull_cmd).await {
        Ok(proc_out) if proc_out.status.success() => true,
        Ok(proc_out) => {
            tracing::warn!(
                "{repo_label} git pull exited with error: {}",
                String::from_utf8_lossy(&proc_out.stderr)
            );
            false
        }
        Err(exec_err) => {
            tracing::warn!("{repo_label} git pull invocation failed: {exec_err}");
            false
        }
    }
}

async fn pull_open_skills_repo(checkout_dir: &Path) -> bool {
    run_ff_only_git_pull(checkout_dir, "open-skills").await
}

fn r#mark_open_skills_synced(checkout_dir: &Path) -> AnyResult<()> {
    let marker_file = checkout_dir.join(OPEN_SKILLS_SYNC_MARKER);
    std::fs::write(marker_file, b"synced")?;
    Ok(())
}

/// Loads a workspace skill descriptor from a regular `SKILL.toml` file.
fn r#load_skill_toml(manifest_file: &Path) -> AnyResult<Skill> {
    if std::fs::symlink_metadata(manifest_file)
        .with_context(|| format!("failed to stat {}", manifest_file.display()))?
        .file_type()
        .is_symlink()
    {
        bail!("skill manifest is a symlink");
    }
    let raw_toml = read_utf8_bounded(manifest_file, MAX_MANIFEST_BYTES)?;
    Ok(skill_from_toml_text(&raw_toml, manifest_file)?)
}

/// Parses `SKILL.toml` text while preserving `toml::de::Error` line/column spans for diagnostics.
fn skill_from_toml_text(toml_source: &str, origin_path: &Path) -> std::result::Result<Skill, toml::de::Error> {
    let parsed: definitions::ParsedTomlManifest = toml::from_str(toml_source)?;
    let header = parsed.skill;
    let descriptor = Skill {
        name: bounded_text(&header.name, MAX_DESCRIPTION_BYTES),
        description: bounded_text(&header.description, MAX_DESCRIPTION_BYTES),
        version: header.version,
        author: header.author,
        tags: header.tags,
        tools: parsed.tools,
        prompts: Vec::default(),
        location: Option::Some(origin_path.to_owned()),
    };
    Ok(descriptor)
}

/// Loads a metadata-only skill descriptor from a `SKILL.md` file inside `skill_dir`.
fn r#load_skill_md(markdown_file: &Path, skill_dir: &Path) -> AnyResult<Skill> {
    let fallback_name = skill_dir.file_name().and_then(|n| n.to_str()).unwrap_or("unknown");
    let meta = load_skill_metadata(markdown_file, fallback_name)?;
    let descriptor = Skill {
        name: meta.name,
        description: meta.description,
        version: String::from(DEFAULT_MANIFEST_VERSION),
        author: Option::None,
        tags: Vec::default(),
        tools: Vec::default(),
        prompts: Vec::default(),
        location: Option::Some(markdown_file.to_owned()),
    };
    Ok(descriptor)
}

fn parse_flat_open_skill_file(markdown_file: &Path) -> AnyResult<Skill> {
    let stem_name = Path::file_stem(markdown_file)
        .and_then(|os| os.to_str())
        .unwrap_or("open-skill");
    let meta = load_skill_metadata(markdown_file, stem_name)?;
    let community_label = String::from("open-skills");
    let descriptor = Skill {
        name: stem_name.to_owned(),
        description: meta.description,
        version: community_label.clone(),
        author: Option::Some(String::from("besoeasy/open-skills")),
        tags: vec![community_label],
        tools: Vec::default(),
        prompts: Vec::default(),
        location: Option::Some(markdown_file.to_owned()),
    };
    Ok(descriptor)
}

fn read_utf8_bounded(path: &Path, max_bytes: u64) -> AnyResult<String> {
    let metadata = std::fs::symlink_metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!("skill manifest is a symlink");
    }
    if !metadata.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    if metadata.len() > max_bytes {
        bail!("{} exceeds the {max_bytes}-byte skill input limit", path.display());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(path)?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        bail!("{} exceeds the {max_bytes}-byte skill input limit", path.display());
    }
    String::from_utf8(bytes).with_context(|| format!("{} is not valid UTF-8", path.display()))
}

fn bounded_text(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut cut = max_bytes;
    while !value.is_char_boundary(cut) {
        cut = cut.saturating_sub(1);
    }
    value.get(..cut).unwrap_or(value).to_owned()
}

fn first_prose_summary_line(markdown_body: &str) -> String {
    for raw_line in markdown_body.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.is_empty() && !raw_line.starts_with('#') {
            return trimmed.to_owned();
        }
    }
    String::from("No description")
}

/// Resolves the local checkout directory for `openclaw-skills` (explicit config or `~/.openprx/openclaw-skills`).
fn resolve_openclaw_skills_dir(configured_dir: Option<&str>) -> Option<PathBuf> {
    non_empty_trimmed_path(configured_dir)
        .or_else(|| crate::config::default_openprx_dir().map(|dir| dir.join("openclaw-skills")))
}

/// Sparse-clones an OpenClaw repository, checking out only `skills/`.
async fn clone_openclaw_skills_repo(checkout_dir: &Path, remote_url: &str) -> bool {
    if !ensure_checkout_parent_dir(checkout_dir, "openclaw-skills") {
        return false;
    }

    let Ok(mut clone_cmd) = git_command(GitScope::NewRepository)
        .await
        .inspect_err(|err| tracing::warn!("could not prepare git clone for openclaw-skills: {err}"))
    else {
        return false;
    };
    clone_cmd
        .args([
            "clone",
            "--depth",
            "1",
            "--filter=blob:none",
            "--sparse",
            "--",
            remote_url,
        ])
        .arg(checkout_dir);

    let clone_outcome = crate::runtime::shell_process::run_managed_output(clone_cmd).await;
    match clone_outcome {
        Ok(proc_out) if proc_out.status.success() => {
            match git_command(GitScope::Repository(checkout_dir)).await {
                Ok(mut sparse_cmd) => {
                    sparse_cmd.args(["sparse-checkout", "set", "skills"]);
                    match crate::runtime::shell_process::run_managed_output(sparse_cmd).await {
                        Ok(sparse_out) if sparse_out.status.success() => {
                            tracing::info!("initialized openclaw-skills at {}", checkout_dir.display());
                        }
                        Ok(sparse_out) => {
                            tracing::warn!(
                                "sparse-checkout set failed ({}); full clone will be used",
                                String::from_utf8_lossy(&sparse_out.stderr)
                            );
                        }
                        Err(err) => {
                            tracing::warn!("failed to run git sparse-checkout for openclaw-skills: {err}");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!("failed to prepare git sparse-checkout for openclaw-skills: {err}");
                }
            }
            true
        }
        Ok(proc_out) => {
            tracing::warn!(
                "openclaw-skills clone exited with error: {}",
                String::from_utf8_lossy(&proc_out.stderr)
            );
            false
        }
        Err(exec_err) => {
            tracing::warn!("openclaw-skills git clone invocation failed: {exec_err}");
            false
        }
    }
}

async fn pull_openclaw_skills_repo(checkout_dir: &Path) -> bool {
    run_ff_only_git_pull(checkout_dir, "openclaw-skills").await
}

fn mark_openclaw_skills_synced(checkout_dir: &Path) -> AnyResult<()> {
    let marker_file = checkout_dir.join(OPENCLAW_SKILLS_SYNC_MARKER);
    std::fs::write(marker_file, b"synced")?;
    Ok(())
}

fn r#parse_frontmatter_scalar(raw_val: &str) -> String {
    let trimmed = raw_val.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') {
        return serde_json::from_str::<String>(trimmed).unwrap_or_else(|_| trimmed.trim_matches('"').to_owned());
    }
    if trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return trimmed.trim_matches('\'').replace("''", "'");
    }
    trimmed.to_owned()
}

/// Extracts `(name, description)` from a `SKILL.md` YAML frontmatter block when both keys exist.
fn parse_skill_frontmatter(raw_markdown: &str) -> Option<(String, String)> {
    let after_open = raw_markdown.strip_prefix("---")?;
    let closing_offset = after_open.find("\n---")?;
    let frontmatter_body = after_open.get(..closing_offset)?;

    let mut parsed_name = None;
    let mut parsed_desc = None;
    for raw_line in frontmatter_body.lines() {
        let stripped = raw_line.trim();
        if let Some(val) = stripped.strip_prefix("name:") {
            parsed_name = Some(parse_frontmatter_scalar(val));
        } else if let Some(val) = stripped.strip_prefix("description:") {
            parsed_desc = Some(parse_frontmatter_scalar(val));
        }
    }

    Some((parsed_name?, parsed_desc?))
}

/// Scans an OpenClaw `skills/` directory in metadata-only lazy mode without following symlinks.
fn load_openclaw_skills_from_dir(claw_skills_root: &Path) -> SkillList {
    let Ok(entries) = sorted_directory_entries(claw_skills_root) else {
        return SkillList::default();
    };

    let mut discovered = SkillList::new();
    for entry in entries {
        if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
            continue;
        }
        let subdir = entry.path();
        if !subdir.is_dir() {
            continue;
        }
        let doc_file = subdir.join("SKILL.md");
        if !doc_file.is_file() {
            continue;
        }
        if std::fs::symlink_metadata(&doc_file).is_ok_and(|meta| meta.file_type().is_symlink()) {
            continue;
        }
        let fallback_name = subdir.file_name().and_then(|n| n.to_str()).unwrap_or("unknown");
        let Ok(metadata) = load_skill_metadata(&doc_file, fallback_name) else {
            continue;
        };

        let origin_tag = String::from("openclaw");
        discovered.push(Skill {
            name: metadata.name,
            description: metadata.description,
            version: origin_tag.clone(),
            author: Option::Some(origin_tag.clone()),
            tags: vec![origin_tag],
            tools: Vec::default(),
            prompts: Vec::default(),
            location: Option::Some(doc_file),
        });
    }
    discovered
}

fn push_escaped_xml_text(buf: &mut String, raw_text: &str) {
    for character in raw_text.chars() {
        match character {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            '\'' => buf.push_str("&apos;"),
            plain => buf.push(plain),
        }
    }
}

fn push_indented_xml_leaf(buf: &mut String, leading_spaces: usize, tag_name: &str, text_val: &str) {
    for _ in 0..leading_spaces {
        buf.push(' ');
    }
    buf.push('<');
    buf.push_str(tag_name);
    buf.push('>');
    push_escaped_xml_text(buf, text_val);
    buf.push_str("</");
    buf.push_str(tag_name);
    buf.push_str(">\n");
}

/// Order a skill catalog by name and collapse duplicate names.
///
/// The rendered section lands inside the provider's cacheable request prefix,
/// so its bytes must be a function of *which* skills are exposed and nothing
/// else.
#[must_use]
pub fn canonical_skill_order(skills: &[Skill]) -> Vec<&Skill> {
    let mut ordered: Vec<&Skill> = skills.iter().collect();
    ordered.sort_by(|left, right| left.name.cmp(&right.name));
    ordered.dedup_by(|left, right| left.name == right.name);
    ordered
}

const PROMPT_SECTION_HEADER: &str = "## Available Skills\n\n\
Skills are listed as metadata and are lazy-loaded.\n\
When a skill is needed, call `skill_read` with its <name> before following its instructions or reading relative resources.\n\n\
<available_skills>\n";

const PROMPT_SECTION_FOOTER: &str = "</available_skills>";

/// Renders the bounded `<available_skills>` XML catalog block for the system prompt.
pub fn r#skills_to_prompt(catalog: &[Skill], workspace_root: &Path) -> String {
    use std::fmt::Write as _;

    if catalog.is_empty() {
        return String::default();
    }

    let ordered = canonical_skill_order(catalog);
    let mut section = String::from(PROMPT_SECTION_HEADER);

    for entry in ordered.into_iter().take(MAX_SKILLS) {
        let mut item_xml = String::new();
        let _ = writeln!(item_xml, "  <skill>");
        push_indented_xml_leaf(
            &mut item_xml,
            4,
            "name",
            &bounded_text(&entry.name, MAX_DESCRIPTION_BYTES),
        );
        push_indented_xml_leaf(
            &mut item_xml,
            4,
            "description",
            &bounded_text(&entry.description, MAX_DESCRIPTION_BYTES),
        );

        let resolved_loc = entry
            .location
            .clone()
            .unwrap_or_else(|| skills_dir(workspace_root).join(&entry.name).join("SKILL.md"));
        push_indented_xml_leaf(
            &mut item_xml,
            4,
            "location",
            &bounded_text(&resolved_loc.display().to_string(), 4096),
        );

        let declared_tools = entry.tools.as_slice();
        if !declared_tools.is_empty() {
            let tools_mark = item_xml.len();
            let _ = writeln!(item_xml, "    <tools>");
            for tool in declared_tools.iter().take(64) {
                let tool_mark = item_xml.len();
                let _ = writeln!(item_xml, "      <tool>");
                push_indented_xml_leaf(&mut item_xml, 8, "name", &bounded_text(&tool.name, 256));
                push_indented_xml_leaf(
                    &mut item_xml,
                    8,
                    "description",
                    &bounded_text(&tool.description, MAX_DESCRIPTION_BYTES),
                );
                push_indented_xml_leaf(&mut item_xml, 8, "kind", &bounded_text(&tool.kind, 64));
                let _ = writeln!(item_xml, "      </tool>");
                if section
                    .len()
                    .saturating_add(item_xml.len())
                    .saturating_add(PROMPT_SECTION_FOOTER.len())
                    > MAX_SKILLS_PROMPT_BYTES
                {
                    item_xml.truncate(tool_mark);
                    break;
                }
            }
            if item_xml.len() == tools_mark + "    <tools>\n".len() {
                item_xml.truncate(tools_mark);
            } else {
                let _ = writeln!(item_xml, "    </tools>");
            }
        }

        let _ = writeln!(item_xml, "  </skill>");
        if section
            .len()
            .saturating_add(item_xml.len())
            .saturating_add(PROMPT_SECTION_FOOTER.len())
            > MAX_SKILLS_PROMPT_BYTES
        {
            break;
        }
        section.push_str(&item_xml);
    }

    section.push_str(PROMPT_SECTION_FOOTER);
    section
}

/// Returns `<workspace_root>/skills`.
pub fn r#skills_dir(workspace_root: &Path) -> PathBuf {
    let subdir = "skills";
    workspace_root.join(subdir)
}

const WORKSPACE_SKILLS_README: &str = concat!(
    "# PRX Skills\n\n",
    "Place each workspace skill in its own folder containing either `SKILL.toml` or `SKILL.md`.\n\n",
    "## Manifest (`SKILL.toml`)\n\n",
    "```toml\n",
    "[skill]\n",
    "name = \"example-skill\"\n",
    "description = \"Summary of capability\"\n",
    "version = \"0.1.0\"\n",
    "```\n\n",
    "## Instructions (`SKILL.md`)\n\n",
    "Author a Markdown document with YAML frontmatter (`name` and `description`) plus step-by-step guidance.\n\n",
    "## CLI management\n\n",
    "```sh\n",
    "prx skills install <remote-or-path>\n",
    "prx skills list\n",
    "```\n",
);

/// Ensures `<workspace_root>/skills` exists and seeds a default `README.md` if absent.
pub fn r#init_skills_dir(workspace_root: &Path) -> AnyResult<()> {
    let target_dir = skills_dir(workspace_root);
    std::fs::create_dir_all(&target_dir)?;

    let readme_file = target_dir.join("README.md");
    if !readme_file.is_file() && std::fs::symlink_metadata(&readme_file).is_err() {
        std::fs::write(&readme_file, WORKSPACE_SKILLS_README)?;
    }
    Ok(())
}

fn r#is_git_source(candidate: &str) -> bool {
    ["https://", "http://", "ssh://", "git://"]
        .into_iter()
        .any(|prefix| has_non_empty_url_authority(candidate, prefix))
        || matches_scp_remote_syntax(candidate)
}

fn has_non_empty_url_authority(candidate: &str, scheme_prefix: &str) -> bool {
    candidate.strip_prefix(scheme_prefix).is_some_and(|remainder| {
        !remainder.starts_with('/') && !remainder.split(['/', '?', '#']).next().unwrap_or_default().is_empty()
    })
}

fn matches_scp_remote_syntax(candidate: &str) -> bool {
    !candidate.contains("://")
        && candidate.split_once(':').is_some_and(|(login_and_host, repo_path)| {
            !repo_path.is_empty()
                && login_and_host.split_once('@').is_some_and(|(account, hostname)| {
                    let valid_part = |segment: &str| !segment.is_empty() && !segment.contains(['/', '\\']);
                    valid_part(account) && valid_part(hostname)
                })
        })
}

pub(crate) fn validate_skill_name(name: &str) -> AnyResult<()> {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        bail!("Invalid skill name: {name}");
    }
    Ok(())
}

fn skill_name_from_source(source: &str) -> AnyResult<String> {
    let without_suffix = source.split(['?', '#']).next().unwrap_or(source).trim_end_matches('/');
    let tail = without_suffix.rsplit(['/', ':']).next().unwrap_or_default();
    let clean_name = tail.strip_suffix(".git").unwrap_or(tail);
    validate_skill_name(clean_name)?;
    Ok(clean_name.to_owned())
}

pub(crate) fn skill_staging_paths(skills_root: &Path, name: &str) -> AnyResult<(PathBuf, PathBuf)> {
    validate_skill_name(name)?;
    std::fs::create_dir_all(skills_root)?;
    let target = skills_root.join(name);
    if std::fs::symlink_metadata(&target).is_ok() {
        bail!("Skill already installed: {name}");
    }
    let staging = skills_root.join(format!(".{name}.staging-{}", uuid::Uuid::new_v4()));
    Ok((staging, target))
}

pub(crate) fn validate_staged_skill(staging: &Path) -> AnyResult<()> {
    if !staging.is_dir() {
        bail!("staged skill is not a directory: {}", staging.display());
    }
    let toml_path = staging.join("SKILL.toml");
    let md_path = staging.join("SKILL.md");
    if !toml_path.is_file() && !md_path.is_file() {
        bail!(
            "staged skill must contain SKILL.toml or SKILL.md at its root: {}",
            staging.display()
        );
    }
    let manifest_path = if toml_path.is_file() { &toml_path } else { &md_path };
    if std::fs::symlink_metadata(manifest_path)?.file_type().is_symlink() {
        bail!(
            "staged skill manifest must not be a symlink: {}",
            manifest_path.display()
        );
    }
    if toml_path.is_file() {
        load_skill_toml(&toml_path)?;
    } else {
        load_skill_md(&md_path, staging)?;
    }
    Ok(())
}

pub(crate) fn mark_staged_skill_untrusted(staging: &Path, source: &str) -> AnyResult<()> {
    let marker = serde_json::to_vec_pretty(&serde_json::json!({
        "trusted": false,
        "source": bounded_text(source, 4096),
        "review_required": true
    }))?;
    std::fs::write(staging.join(UNTRUSTED_ORIGIN_MARKER), marker)?;
    Ok(())
}

pub(crate) fn activate_staged_skill(staging: &Path, target: &Path, workspace_dir: &Path) -> AnyResult<PathBuf> {
    validate_staged_skill(staging)?;
    if std::fs::symlink_metadata(target).is_ok() {
        bail!("skill activation target already exists: {}", target.display());
    }
    std::fs::rename(staging, target).with_context(|| {
        format!(
            "failed to atomically activate staged skill {} as {}",
            staging.display(),
            target.display()
        )
    })?;
    invalidate_skill_catalog(workspace_dir);
    Ok(target.to_path_buf())
}

pub(crate) fn cleanup_staged_skill(staging: &Path) {
    let _ = remove_skill_path(staging);
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledSkillState {
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    /// `active`, `disabled` or `broken`.
    pub state: &'static str,
    /// Why the entry does not load; set only when `state` is `broken`.
    pub error: Option<diagnose::SkillDiagnostic>,
}

/// Return workspace-owned skill entries, including disabled entries that are
/// intentionally absent from the active runtime catalog.
pub fn installed_skill_states(workspace_dir: &Path) -> AnyResult<Vec<InstalledSkillState>> {
    let root = skills_dir(workspace_dir);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut states = Vec::new();
    for entry in sorted_directory_entries(&root)? {
        let Some((directory_name, path, loaded)) = diagnose::diagnose_workspace_entry(&entry) else {
            continue;
        };
        let enabled = !disabled_skill_marker(workspace_dir, &directory_name).is_file();
        states.push(match loaded {
            Ok(skill) => InstalledSkillState {
                name: skill.name,
                path,
                enabled,
                state: if enabled { "active" } else { "disabled" },
                error: None,
            },
            Err(diagnostic) => InstalledSkillState {
                name: directory_name,
                path,
                enabled,
                state: "broken",
                error: Some(diagnostic),
            },
        });
    }
    Ok(states)
}

/// Install a workspace skill from a Git remote or an explicit local directory.
/// The active target is published only after the staged skill validates.
pub async fn install_skill_from_source(workspace_dir: &Path, source: &str) -> AnyResult<PathBuf> {
    let catalog_root = skills_dir(workspace_dir);
    let derived_name = if is_git_source(source) {
        skill_name_from_source(source)?
    } else {
        let local_src = Path::new(source);
        let Some(os_tail) = local_src.file_name() else {
            bail!("Source path has no valid skill name: {source}");
        };
        let Some(utf8_tail) = os_tail.to_str() else {
            bail!("Source path has no valid skill name: {source}");
        };
        validate_skill_name(utf8_tail)?;
        utf8_tail.to_owned()
    };
    let (staging, target) = skill_staging_paths(&catalog_root, &derived_name)?;

    let staging_result: AnyResult<()> = async {
        if is_git_source(source) {
            let mut cmd = git_command(GitScope::NewRepository).await?;
            cmd.args(["clone", "--depth", "1", source]).arg(&staging);
            let output = crate::runtime::shell_process::run_managed_output(cmd).await?;
            if !output.status.success() {
                bail!("Git clone failed: {}", String::from_utf8_lossy(&output.stderr));
            }
            mark_staged_skill_untrusted(&staging, source)?;
            return Ok(());
        }

        let canonical_src = Path::new(source)
            .canonicalize()
            .with_context(|| format!("Source path does not exist: {source}"))?;

        #[cfg(not(windows))]
        {
            #[cfg(target_family = "unix")]
            {
                std::os::unix::fs::symlink(&canonical_src, &staging)?;
            }
            #[cfg(not(target_family = "unix"))]
            {
                replicate_directory_tree(&canonical_src, &staging)?;
            }
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::symlink_dir;
            if symlink_dir(&canonical_src, &staging).is_err() {
                let mut junction_cmd = tokio::process::Command::new("cmd");
                junction_cmd.args(["/C", "mklink", "/J"]);
                junction_cmd.arg(&staging).arg(&canonical_src).kill_on_drop(true);
                let junction_result = junction_cmd.output().await;
                if !junction_result.as_ref().is_ok_and(|output| output.status.success()) {
                    replicate_directory_tree(&canonical_src, &staging)?;
                }
            }
        }
        Ok(())
    }
    .await;

    if let Err(error) = staging_result {
        cleanup_staged_skill(&staging);
        return Err(error);
    }
    if let Some(staged_skill) = load_skill_from_entry_dir(&staging) {
        let duplicate = installed_skill_states(workspace_dir)?
            .into_iter()
            .any(|installed| installed.state != "broken" && installed.name.eq_ignore_ascii_case(&staged_skill.name));
        if duplicate {
            cleanup_staged_skill(&staging);
            bail!("Skill already installed with manifest name: {}", staged_skill.name);
        }
    }
    if let Err(error) = activate_staged_skill(&staging, &target, workspace_dir) {
        cleanup_staged_skill(&staging);
        return Err(error);
    }
    Ok(target)
}

/// Create a new instruction skill through the same staged activation boundary
/// used by remote and local installs.
pub fn create_instruction_skill(
    workspace_dir: &Path,
    name: &str,
    description: &str,
    instructions: &str,
) -> AnyResult<PathBuf> {
    validate_skill_name(name)?;
    if instructions.trim().is_empty() {
        bail!("Skill instructions cannot be empty");
    }
    let (staging, target) = skill_staging_paths(&skills_dir(workspace_dir), name)?;
    let staged = (|| -> AnyResult<()> {
        std::fs::create_dir(&staging)?;
        let description = bounded_text(description.trim(), MAX_DESCRIPTION_BYTES);
        let body = format!("# {name}\n\n{description}\n\n{}\n", instructions.trim());
        std::fs::write(staging.join("SKILL.md"), body)?;
        activate_staged_skill(&staging, &target, workspace_dir)?;
        Ok(())
    })();
    if let Err(error) = staged {
        cleanup_staged_skill(&staging);
        return Err(error);
    }
    Ok(target)
}

pub fn set_installed_skill_enabled(workspace_dir: &Path, name: &str, enabled: bool) -> AnyResult<PathBuf> {
    let path = resolve_installed_skill_path(workspace_dir, name)?;
    let directory_name = installed_directory_name(&path)?;
    let marker = disabled_skill_marker(workspace_dir, &directory_name);
    if enabled {
        if marker.exists() {
            std::fs::remove_file(&marker)?;
        }
    } else {
        let parent = marker
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Invalid disabled skill marker path"))?;
        std::fs::create_dir_all(parent)?;
        std::fs::write(&marker, b"disabled")?;
    }
    invalidate_skill_catalog(workspace_dir);
    Ok(path)
}

pub fn validate_installed_skill(workspace_dir: &Path, name: &str) -> AnyResult<PathBuf> {
    let path = resolve_installed_skill_path(workspace_dir, name)?;
    if let Err(diagnostic) = diagnose::diagnose_entry(&path) {
        return Err(diagnose::SkillBroken {
            name: name.to_owned(),
            path,
            diagnostic,
        }
        .into());
    }
    validate_staged_skill(&path)?;
    Ok(path)
}

pub fn remove_installed_skill(workspace_dir: &Path, name: &str) -> AnyResult<()> {
    let path = resolve_installed_skill_path(workspace_dir, name)?;
    let directory_name = installed_directory_name(&path)?;
    remove_skill_path(&path)?;
    let marker = disabled_skill_marker(workspace_dir, &directory_name);
    if marker.exists() {
        std::fs::remove_file(marker)?;
    }
    invalidate_skill_catalog(workspace_dir);
    Ok(())
}

/// Update an installed Git skill by fetching its recorded source into a fresh
/// staging directory and atomically swapping it into place. Local linked skills
/// already track their source and are therefore only revalidated.
pub async fn update_installed_skill(workspace_dir: &Path, name: &str) -> AnyResult<PathBuf> {
    let root = skills_dir(workspace_dir);
    let target = resolve_installed_skill_path(workspace_dir, name)?;
    let directory_name = installed_directory_name(&target)?;
    let metadata = std::fs::symlink_metadata(&target)?;
    if metadata.file_type().is_symlink() {
        validate_staged_skill(&target)?;
        invalidate_skill_catalog(workspace_dir);
        return Ok(target);
    }

    let marker_path = target.join(UNTRUSTED_ORIGIN_MARKER);
    let marker: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&marker_path)
            .with_context(|| format!("Skill '{name}' has no recorded remote source and cannot be updated"))?,
    )?;
    let source = marker
        .get("source")
        .and_then(serde_json::Value::as_str)
        .filter(|source| is_git_source(source))
        .ok_or_else(|| anyhow::anyhow!("Skill '{name}' has no valid recorded Git source"))?;
    let staging = root.join(format!(".{directory_name}.staging-{}", uuid::Uuid::new_v4()));
    let backup = root.join(format!(".{directory_name}.backup-{}", uuid::Uuid::new_v4()));
    let updated = async {
        let mut cmd = git_command(GitScope::NewRepository).await?;
        cmd.args(["clone", "--depth", "1", source]).arg(&staging);
        let output = crate::runtime::shell_process::run_managed_output(cmd).await?;
        if !output.status.success() {
            bail!("Git clone failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        mark_staged_skill_untrusted(&staging, source)?;
        validate_staged_skill(&staging)?;
        std::fs::rename(&target, &backup)?;
        if let Err(error) = std::fs::rename(&staging, &target) {
            let _ = std::fs::rename(&backup, &target);
            return Err(error.into());
        }
        cleanup_staged_skill(&backup);
        invalidate_skill_catalog(workspace_dir);
        Ok::<_, anyhow::Error>(target.clone())
    }
    .await;
    if updated.is_err() {
        cleanup_staged_skill(&staging);
    }
    updated
}

fn remove_skill_path(path: &Path) -> AnyResult<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || metadata.is_file() {
        std::fs::remove_file(path)?;
    } else {
        std::fs::remove_dir_all(path)?;
    }
    Ok(())
}

#[cfg(any(target_os = "windows", not(target_family = "unix")))]
fn replicate_directory_tree(origin_dir: &Path, target_dir: &Path) -> AnyResult<()> {
    std::fs::create_dir_all(target_dir)?;
    for item in std::fs::read_dir(origin_dir)? {
        let dir_item = item?;
        let item_origin = dir_item.path();
        let item_target = target_dir.join(dir_item.file_name());
        if item_origin.is_dir() {
            replicate_directory_tree(&item_origin, &item_target)?;
        } else {
            std::fs::copy(&item_origin, &item_target)?;
        }
    }
    Ok(())
}

fn render_skill_list_cli(workspace_root: &Path, runtime_cfg: &crate::config::Config) -> AnyResult<()> {
    let active_catalog = load_skills_with_config(workspace_root, runtime_cfg);
    let disabled_entries = installed_skill_states(workspace_root)?
        .into_iter()
        .filter(|item| !item.enabled && item.state != "broken")
        .collect::<Vec<_>>();
    let broken_entries = diagnose::broken_skills(workspace_root, runtime_cfg);

    if active_catalog.is_empty() && disabled_entries.is_empty() && broken_entries.is_empty() {
        let empty_hint = "No workspace skills installed.\n\
             Native skill management is available to the agent through skills_manage.\n\n\
             \x20 Create one: mkdir -p ~/.openprx/workspace/skills/my-skill\n\
             \x20             echo '# My Skill' > ~/.openprx/workspace/skills/my-skill/SKILL.md\n\n\
             \x20 Or install: prx skills install <source>\n";
        println!("{empty_hint}");
        return Ok(());
    }

    let active_len = active_catalog.len();
    let disabled_len = disabled_entries.len();
    let broken_len = broken_entries.len();
    let header_line = if broken_len == 0 {
        format!("Skills ({active_len} active, {disabled_len} disabled):\n")
    } else {
        format!("Skills ({active_len} active, {disabled_len} disabled, {broken_len} broken):\n")
    };
    println!("{header_line}");

    for entry in &active_catalog {
        let styled_title = console::style(&entry.name).white().bold();
        let styled_ver = console::style(format!("v{}", entry.version)).dim();
        println!("  {styled_title} {styled_ver} — {}", entry.description);
        if !entry.tools.is_empty() {
            let tool_names: Vec<&str> = entry.tools.iter().map(|tool| tool.name.as_str()).collect();
            println!("    Tools: {}", tool_names.join(", "));
        }
        if !entry.tags.is_empty() {
            let joined_tags = entry.tags.join(", ");
            println!("    Tags:  {joined_tags}");
        }
    }
    for inactive in &disabled_entries {
        let styled_title = console::style(&inactive.name).white().bold();
        let badge = console::style("disabled").yellow();
        println!("  {styled_title} {badge} — {}", inactive.path.display());
    }
    for invalid in &broken_entries {
        let diag = &invalid.diagnostic;
        let styled_title = console::style(&invalid.name_hint).white().bold();
        let badge = console::style("broken").red();
        println!("  {styled_title} {badge} — {} {}", diag.location(), diag.message);
    }
    println!("\n");
    Ok(())
}

/// Dispatches `prx skills` subcommands.
pub async fn handle_command(subcommand: crate::SkillCommands, runtime_cfg: &crate::config::Config) -> AnyResult<()> {
    let ws_root = runtime_cfg.workspace_dir.as_path();
    let check_glyph = console::style("✓").green().bold();
    match subcommand {
        crate::SkillCommands::List => render_skill_list_cli(ws_root, runtime_cfg)?,
        crate::SkillCommands::Sync => {
            let synced_count = sync_community_skill_repositories(runtime_cfg, &mut |line| println!("  {line}")).await?;
            if synced_count > 0 {
                println!("  {check_glyph} Community skill repositories synchronized.");
            }
        }
        crate::SkillCommands::Install { source: install_src } => {
            println!("Installing skill from: {install_src}");
            let installed_path = install_skill_from_source(ws_root, &install_src).await?;
            println!(
                "  {check_glyph} Skill installed atomically at {}.",
                installed_path.display()
            );
        }
        crate::SkillCommands::Remove { name: target_name } => {
            remove_installed_skill(ws_root, &target_name)?;
            println!("  {check_glyph} Skill '{target_name}' removed.");
        }
        crate::SkillCommands::Update { name: target_name } => {
            let updated_path = update_installed_skill(ws_root, &target_name).await?;
            let updated_disp = updated_path.display();
            println!("  {check_glyph} Skill '{target_name}' updated at {updated_disp}.");
        }
        crate::SkillCommands::Repair { name: target_name } => {
            let outcome = repair::repair_installed_skill(ws_root, &target_name).await?;
            if !outcome.valid {
                eprintln!("{}", outcome.cli_text());
                bail!("skill '{target_name}' could not be repaired");
            }
            println!("  {check_glyph} {}", outcome.cli_text());
        }
        crate::SkillCommands::Enable { name: target_name } => {
            set_installed_skill_enabled(ws_root, &target_name, true)?;
            println!("  {check_glyph} Skill '{target_name}' enabled.");
        }
        crate::SkillCommands::Disable { name: target_name } => {
            set_installed_skill_enabled(ws_root, &target_name, false)?;
            println!("  {check_glyph} Skill '{target_name}' disabled.");
        }
        crate::SkillCommands::Lifecycle { command: lc_cmd } => {
            lifecycle_cli::handle(lc_cmd, runtime_cfg).await?;
        }
    }
    Ok(())
}

#[cfg(all(test, not(doc)))]
mod tests;

#[cfg(all(test, not(doc)))]
mod r#symlink_tests;
