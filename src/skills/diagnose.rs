//! Structured diagnosis of skill entries that fail to load.
//!
//! The loaders drop an entry that does not parse. This module keeps the same
//! parse and returns the error as data, so a broken skill can be listed, named
//! in `validate` and repaired instead of vanishing from the catalog.

use super::{
    MAX_MANIFEST_BYTES, MAX_SKILL_FRONTMATTER_BYTES, MAX_SKILLS, Skill, bounded_text, load_skill_md,
    resolve_open_skills_dir, resolve_openclaw_skills_dir, skill_from_toml_text, sorted_directory_entries,
    validate_skill_name,
};
use serde::Serialize;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 512;

/// Why one skill entry does not load, with the position of the problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillDiagnostic {
    pub file: PathBuf,
    /// 1-based line of the problem, when the parser reports one.
    pub line: Option<u32>,
    /// 1-based column (in characters) of the problem, when the parser reports one.
    pub column: Option<u32>,
    /// One of `toml_parse`, `frontmatter_unclosed`, `not_utf8`, `too_large`,
    /// `manifest_missing`, `manifest_symlink`, `link_target_missing`.
    pub kind: &'static str,
    pub message: String,
}

impl SkillDiagnostic {
    pub(super) fn new(file: &Path, kind: &'static str, message: &str) -> Self {
        Self {
            file: file.to_path_buf(),
            line: None,
            column: None,
            kind,
            message: bounded_message(message),
        }
    }

    const fn at(mut self, line: u32, column: Option<u32>) -> Self {
        self.line = Some(line);
        self.column = column;
        self
    }

    /// `file`, `file:line` or `file:line:column`.
    pub fn location(&self) -> String {
        match (self.line, self.column) {
            (Some(line), Some(column)) => format!("{}:{line}:{column}", self.file.display()),
            (Some(line), None) => format!("{}:{line}", self.file.display()),
            _ => self.file.display().to_string(),
        }
    }

    /// `location: message`.
    pub fn describe(&self) -> String {
        format!("{}: {}", self.location(), self.message)
    }
}

/// Typed error for operations on a skill that does not load.
#[derive(Debug, Clone)]
pub struct SkillBroken {
    pub name: String,
    pub path: PathBuf,
    pub diagnostic: SkillDiagnostic,
}

impl std::fmt::Display for SkillBroken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "skill {} is broken: {}", self.name, self.diagnostic.describe())
    }
}

impl std::error::Error for SkillBroken {}

/// A skill entry that exists on disk but does not load.
#[derive(Debug, Clone, Serialize)]
pub struct BrokenSkill {
    /// Directory name (or file stem for an open-skills single file).
    pub name_hint: String,
    pub path: PathBuf,
    /// `workspace` or `community`.
    pub origin: &'static str,
    pub diagnostic: SkillDiagnostic,
}

fn bounded_message(message: &str) -> String {
    let inert = crate::multimodal::make_media_markers_inert(message);
    bounded_text(&inert, MAX_DIAGNOSTIC_MESSAGE_BYTES)
}

fn line_col(text: &str, offset: usize) -> (u32, u32) {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let before = text.get(..end).unwrap_or_default();
    let line = before.matches('\n').count().saturating_add(1);
    let column = before
        .rsplit('\n')
        .next()
        .map_or(0, |last| last.chars().count())
        .saturating_add(1);
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(column).unwrap_or(u32::MAX),
    )
}

/// The first `MAX_SKILL_FRONTMATTER_BYTES` of a `SKILL.md` as the metadata
/// loader sees them: cut at a character boundary.
pub(super) fn md_window(text: &str) -> &str {
    let limit = usize::try_from(MAX_SKILL_FRONTMATTER_BYTES).unwrap_or(usize::MAX);
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default()
}

fn frontmatter_unclosed(window: &str) -> bool {
    window.strip_prefix("---\n").is_some_and(|rest| !rest.contains("\n---"))
}

/// Whether `SKILL.md` text passes the loader's front matter rule.
pub(super) fn md_text_is_valid(text: &str) -> bool {
    !frontmatter_unclosed(md_window(text))
}

/// Whether `SKILL.toml` text parses as a skill manifest.
pub(super) fn toml_text_is_valid(text: &str, path: &Path) -> bool {
    skill_from_toml_text(text, path).is_ok()
}

fn toml_diagnostic(path: &Path, text: &str, error: &toml::de::Error) -> SkillDiagnostic {
    let diagnostic = SkillDiagnostic::new(path, "toml_parse", error.message());
    match error.span() {
        Some(span) => {
            let (line, column) = line_col(text, span.start);
            diagnostic.at(line, Some(column))
        }
        None => diagnostic,
    }
}

fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn diagnose_toml(path: &Path) -> Result<Skill, SkillDiagnostic> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        SkillDiagnostic::new(path, "manifest_missing", &format!("cannot stat the manifest: {error}"))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(SkillDiagnostic::new(
            path,
            "manifest_symlink",
            "skill manifest path is a symlink",
        ));
    }
    if !metadata.is_file() {
        return Err(SkillDiagnostic::new(
            path,
            "manifest_missing",
            "skill manifest path is not a regular file",
        ));
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(SkillDiagnostic::new(
            path,
            "too_large",
            &format!("the manifest exceeds the {MAX_MANIFEST_BYTES}-byte skill input limit"),
        ));
    }
    let mut bytes = Vec::new();
    open_no_follow(path)
        .and_then(|file| file.take(MAX_MANIFEST_BYTES.saturating_add(1)).read_to_end(&mut bytes))
        .map_err(|error| {
            SkillDiagnostic::new(path, "manifest_missing", &format!("cannot read the manifest: {error}"))
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
        return Err(SkillDiagnostic::new(
            path,
            "too_large",
            &format!("the manifest exceeds the {MAX_MANIFEST_BYTES}-byte skill input limit"),
        ));
    }
    let text = String::from_utf8(bytes).map_err(|error| {
        SkillDiagnostic::new(
            path,
            "not_utf8",
            &format!(
                "the manifest is not valid UTF-8 (invalid byte at offset {})",
                error.utf8_error().valid_up_to()
            ),
        )
    })?;
    skill_from_toml_text(&text, path).map_err(|error| toml_diagnostic(path, &text, &error))
}

/// The same checks `load_skill_metadata` applies to a markdown manifest, with
/// the failure kept as data.
fn check_md(path: &Path) -> Result<(), SkillDiagnostic> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        SkillDiagnostic::new(path, "manifest_missing", &format!("cannot stat the manifest: {error}"))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(SkillDiagnostic::new(
            path,
            "manifest_symlink",
            "skill metadata path is a symlink",
        ));
    }
    let mut bytes = Vec::new();
    open_no_follow(path)
        .and_then(|file| file.take(MAX_SKILL_FRONTMATTER_BYTES).read_to_end(&mut bytes))
        .map_err(|error| {
            SkillDiagnostic::new(path, "manifest_missing", &format!("cannot read the manifest: {error}"))
        })?;
    let prefix = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(bytes.get(..error.valid_up_to()).unwrap_or_default()).unwrap_or_default()
        }
        Err(error) => {
            return Err(SkillDiagnostic::new(
                path,
                "not_utf8",
                &format!(
                    "the manifest is not valid UTF-8 (invalid byte at offset {})",
                    error.valid_up_to()
                ),
            ));
        }
    };
    if frontmatter_unclosed(prefix) {
        return Err(SkillDiagnostic::new(
            path,
            "frontmatter_unclosed",
            "front matter opened by --- has no closing --- line within the metadata window",
        )
        .at(1, Some(1)));
    }
    Ok(())
}

fn diagnose_md(path: &Path, dir: &Path) -> Result<Skill, SkillDiagnostic> {
    check_md(path)?;
    load_skill_md(path, dir).map_err(|error| SkillDiagnostic::new(path, "manifest_missing", &error.to_string()))
}

fn manifest_present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink() || metadata.is_file())
}

/// Which manifest file a skill directory is loaded from: `SKILL.toml` first,
/// then `SKILL.md`, exactly as the loaders choose.
pub(super) fn manifest_of(dir: &Path) -> Option<PathBuf> {
    let toml_path = dir.join("SKILL.toml");
    if manifest_present(&toml_path) {
        return Some(toml_path);
    }
    let md_path = dir.join("SKILL.md");
    manifest_present(&md_path).then_some(md_path)
}

fn link_target_missing(dir: &Path) -> SkillDiagnostic {
    let target = std::fs::read_link(dir).map_or_else(|_| "unknown".to_string(), |target| target.display().to_string());
    SkillDiagnostic::new(
        dir,
        "link_target_missing",
        &format!("the linked skill source does not exist: {target}"),
    )
}

/// Load one skill directory with the same parse as the catalog loaders, keeping
/// the error.
pub fn diagnose_entry(dir: &Path) -> Result<Skill, SkillDiagnostic> {
    match manifest_of(dir) {
        Some(path) if path.file_name().is_some_and(|name| name == "SKILL.toml") => diagnose_toml(&path),
        Some(path) => diagnose_md(&path, dir),
        None => {
            let is_link = std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.file_type().is_symlink());
            if is_link && !dir.exists() {
                Err(link_target_missing(dir))
            } else {
                Err(SkillDiagnostic::new(
                    dir,
                    "manifest_missing",
                    "the directory has neither SKILL.toml nor SKILL.md",
                ))
            }
        }
    }
}

/// Diagnose a directory entry of the workspace skills root. `None` for entries
/// that are not skill directories (files, dot entries, invalid names).
pub(super) fn diagnose_workspace_entry(
    entry: &std::fs::DirEntry,
) -> Option<(String, PathBuf, Result<Skill, SkillDiagnostic>)> {
    let path = entry.path();
    let name = entry.file_name().to_str().map(ToString::to_string)?;
    if name.starts_with('.') || validate_skill_name(&name).is_err() {
        return None;
    }
    let dangling_link = entry.file_type().is_ok_and(|kind| kind.is_symlink()) && !path.exists();
    if !path.is_dir() && !dangling_link {
        return None;
    }
    let result = diagnose_entry(&path);
    Some((name, path, result))
}

/// Every skill entry that exists but does not load: the workspace root, the
/// community open-skills single files and the OpenClaw checkout.
pub fn broken_skills(workspace_dir: &Path, config: &crate::config::Config) -> Vec<BrokenSkill> {
    let mut broken = Vec::new();
    let workspace_root = super::skills_dir(workspace_dir);
    for entry in sorted_directory_entries(&workspace_root).unwrap_or_default() {
        if let Some((name, path, Err(diagnostic))) = diagnose_workspace_entry(&entry) {
            broken.push(BrokenSkill {
                name_hint: name,
                path,
                origin: "workspace",
                diagnostic,
            });
        }
    }
    if let Some(root) = resolve_open_skills_dir(config.skills.open_skills_dir.as_deref()) {
        for entry in sorted_directory_entries(&root).unwrap_or_default() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_symlink())
                || !path.is_file()
                || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if stem.eq_ignore_ascii_case("README") {
                continue;
            }
            if let Err(diagnostic) = check_md(&path) {
                broken.push(BrokenSkill {
                    name_hint: stem.to_string(),
                    path,
                    origin: "community",
                    diagnostic,
                });
            }
        }
    }
    if let Some(root) = resolve_openclaw_skills_dir(config.skills.openclaw_skills_dir.as_deref()) {
        for entry in sorted_directory_entries(&root.join("skills")).unwrap_or_default() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_symlink()) || !path.is_dir() {
                continue;
            }
            let md_path = path.join("SKILL.md");
            if !md_path.exists() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            // The community loader skips a symlinked manifest without a diagnosis.
            if std::fs::symlink_metadata(&md_path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                continue;
            }
            if let Err(diagnostic) = check_md(&md_path) {
                broken.push(BrokenSkill {
                    name_hint: name,
                    path,
                    origin: "community",
                    diagnostic,
                });
            }
        }
    }
    broken.truncate(MAX_SKILLS);
    broken
}
