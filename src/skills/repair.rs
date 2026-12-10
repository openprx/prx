//! Deterministic repair of a skill that does not load.
//!
//! No model is involved. The recoverable manifest problems are fixed in memory
//! and written only after the original has been copied to a verified backup;
//! a Git-installed skill can be restored from its source with the broken
//! directory kept. Nothing is ever deleted: replaced content stays as a `.bak`
//! file or a `.broken-<UTC>` directory.

use super::diagnose::{SkillDiagnostic, diagnose_entry, manifest_of, md_text_is_valid, toml_text_is_valid};
use super::{
    MAX_MANIFEST_BYTES, UNTRUSTED_ORIGIN_MARKER, installed_directory_name, invalidate_skill_catalog, is_git_source,
    mark_staged_skill_untrusted, resolve_installed_skill_path, skill_from_toml_text, skills_dir, validate_staged_skill,
};
use crate::security::git_launch::{GitScope, git_command};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The outcome of one `repair` call.
#[derive(Debug, Clone, Serialize)]
pub struct RepairReport {
    pub name: String,
    pub path: PathBuf,
    /// The skill loads after the call.
    pub valid: bool,
    /// Something was written or restored.
    pub repaired: bool,
    /// The repair steps applied, or tried when nothing made the skill valid.
    pub actions: Vec<&'static str>,
    /// The `.bak` file, or the kept `.broken-<UTC>` directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<PathBuf>,
    /// The diagnostic of the skill as it was found, when it was not repaired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<SkillDiagnostic>,
    /// A failed re-clone, with the reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// What to do next when no deterministic repair applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Where the write went when the skill is linked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl RepairReport {
    fn new(name: &str, path: &Path) -> Self {
        Self {
            name: name.to_string(),
            path: path.to_path_buf(),
            valid: false,
            repaired: false,
            actions: Vec::new(),
            backup: None,
            error: None,
            failure: None,
            next: None,
            note: None,
        }
    }

    /// Human-readable text for `prx skills repair`.
    pub fn cli_text(&self) -> String {
        if self.valid && self.repaired {
            let mut text = format!(
                "Skill '{}' repaired ({}). Backup: {}",
                self.name,
                self.actions.join(", "),
                self.backup
                    .as_ref()
                    .map_or_else(String::new, |path| path.display().to_string())
            );
            if let Some(note) = &self.note {
                text.push_str(&format!("\n{note}"));
            }
            return text;
        }
        if self.valid {
            return format!("Skill '{}' is valid; nothing to repair.", self.name);
        }
        let mut text = format!("Skill '{}' was not repaired.", self.name);
        if let Some(error) = &self.error {
            text.push_str(&format!("\n  {}", error.describe()));
        }
        if let Some(failure) = &self.failure {
            text.push_str(&format!("\n  {failure}"));
        }
        if let Some(next) = &self.next {
            text.push_str(&format!("\n  Next: {next}"));
        }
        text
    }
}

fn timestamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

/// A manifest text that parses, with the steps that produced it.
struct Normalised {
    text: String,
    actions: Vec<&'static str>,
    valid: bool,
}

fn is_key_value_line(line: &str) -> bool {
    let Some((key, rest)) = line.split_once(':') else {
        return false;
    };
    !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        && rest.chars().next().is_some_and(char::is_whitespace)
}

/// `SKILL.md` front matter opened by `---` with no closing marker: insert the
/// marker at the first blank line when every line before it is `key: value`.
fn close_frontmatter(text: &str) -> Option<String> {
    let rest = text.strip_prefix("---\n")?;
    let lines: Vec<&str> = rest.split('\n').collect();
    let blank = lines.iter().position(|line| line.trim().is_empty())?;
    let head = lines.get(..blank)?;
    if head.is_empty() || !head.iter().all(|line| is_key_value_line(line)) {
        return None;
    }
    let tail = lines.get(blank..)?;
    Some(format!("---\n{}\n---\n{}", head.join("\n"), tail.join("\n")))
}

fn unescaped_quote_count(line: &str) -> usize {
    let mut count = 0usize;
    let mut backslashes = 0usize;
    for ch in line.chars() {
        if ch == '"' && backslashes % 2 == 0 {
            count = count.saturating_add(1);
        }
        backslashes = if ch == '\\' { backslashes.saturating_add(1) } else { 0 };
    }
    count
}

/// `SKILL.toml` without a `[skill]` table but with top-level `name` and
/// `description`: insert `[skill]` as the first line.
fn add_skill_header(text: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(text).ok()?;
    if table.contains_key("skill") {
        return None;
    }
    let is_text = |key: &str| table.get(key).is_some_and(toml::Value::is_str);
    (is_text("name") && is_text("description")).then(|| format!("[skill]\n{text}"))
}

/// Candidate texts with one single-line basic string closed at the end of its
/// line. The error line (or the line before it, when the error points at the
/// start of a line) must hold an odd number of unescaped quotes, no `#`, no
/// triple quote and no trailing white space.
fn close_toml_string_candidates(text: &str, path: &Path) -> Vec<String> {
    let Err(error) = skill_from_toml_text(text, path) else {
        return Vec::new();
    };
    let Some(span) = error.span() else {
        return Vec::new();
    };
    let offset = span.start.min(text.len());
    let error_line = text.get(..offset).unwrap_or_default().matches('\n').count();
    let mut indexes = vec![error_line];
    if error_line > 0 {
        indexes.push(error_line.saturating_sub(1));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut candidates = Vec::new();
    for index in indexes {
        let Some(line) = lines.get(index) else {
            continue;
        };
        let closable = !line.is_empty()
            && !line.contains("\"\"\"")
            && !line.contains('#')
            && !line.ends_with(char::is_whitespace)
            && unescaped_quote_count(line) % 2 == 1;
        if !closable {
            continue;
        }
        let rebuilt: Vec<String> = lines
            .iter()
            .enumerate()
            .map(|(position, original)| {
                if position == index {
                    format!("{original}\"")
                } else {
                    (*original).to_string()
                }
            })
            .collect();
        candidates.push(rebuilt.join("\n"));
    }
    candidates
}

/// Apply the recoverable fixes in order, stopping at the first text that loads.
fn normalise(original: &str, manifest: &Path, is_toml: bool) -> Normalised {
    let is_valid = |text: &str| {
        if is_toml {
            toml_text_is_valid(text, manifest)
        } else {
            md_text_is_valid(text)
        }
    };
    let mut text = original.to_string();
    let mut actions: Vec<&'static str> = Vec::new();
    if let Some(rest) = text.strip_prefix('\u{feff}') {
        text = rest.to_string();
        actions.push("bom");
        if is_valid(&text) {
            return Normalised {
                text,
                actions,
                valid: true,
            };
        }
    }
    if text.contains("\r\n") {
        text = text.replace("\r\n", "\n");
        actions.push("crlf");
        if is_valid(&text) {
            return Normalised {
                text,
                actions,
                valid: true,
            };
        }
    }
    if is_toml {
        for candidate in close_toml_string_candidates(&text, manifest) {
            if is_valid(&candidate) {
                actions.push("close_string");
                return Normalised {
                    text: candidate,
                    actions,
                    valid: true,
                };
            }
            if let Some(with_header) = add_skill_header(&candidate)
                && is_valid(&with_header)
            {
                actions.push("close_string");
                actions.push("add_skill_header");
                return Normalised {
                    text: with_header,
                    actions,
                    valid: true,
                };
            }
        }
        if let Some(with_header) = add_skill_header(&text)
            && is_valid(&with_header)
        {
            actions.push("add_skill_header");
            return Normalised {
                text: with_header,
                actions,
                valid: true,
            };
        }
    } else if let Some(closed) = close_frontmatter(&text)
        && is_valid(&closed)
    {
        actions.push("close_frontmatter");
        return Normalised {
            text: closed,
            actions,
            valid: true,
        };
    }
    Normalised {
        text: original.to_string(),
        actions,
        valid: false,
    }
}

fn read_manifest_bytes(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .ok()?
        .take(MAX_MANIFEST_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    (u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_MANIFEST_BYTES).then_some(bytes)
}

/// Replace `target` with `bytes` through a temp file in the same directory, so
/// a failed write leaves the original untouched.
fn atomic_replace(target: &Path, bytes: &[u8]) -> Result<()> {
    let dir = target.parent().context("manifest has no parent directory")?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .context("manifest has no valid file name")?;
    let temp = dir.join(format!(".{file_name}.prx-repair-{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| -> Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match std::fs::symlink_metadata(target) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    bail!("manifest {} became a symlink", target.display());
                }
                std::fs::set_permissions(&temp, metadata.permissions())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        std::fs::rename(&temp, target)?;
        Ok(())
    })();
    if written.is_err() {
        // The temp file is this call's own scratch file, never user content.
        let _ = std::fs::remove_file(&temp);
    }
    written.with_context(|| format!("failed to write {}", target.display()))
}

/// Copy `original` to `<file>.prx-repair-<UTC>.bak` next to `target` and read
/// it back. An existing backup is never overwritten: a counter is appended.
fn write_backup(target: &Path, original: &[u8]) -> Result<PathBuf> {
    let dir = target.parent().context("manifest has no parent directory")?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .context("manifest has no valid file name")?;
    let stamp = timestamp();
    for attempt in 0..1000u32 {
        let name = if attempt == 0 {
            format!("{file_name}.prx-repair-{stamp}.bak")
        } else {
            format!("{file_name}.prx-repair-{stamp}-{attempt}.bak")
        };
        let backup = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&backup) {
            Ok(mut file) => {
                file.write_all(original)?;
                file.sync_all()?;
                drop(file);
                if std::fs::read(&backup)? != original {
                    bail!(
                        "backup {} does not match the original; manifest left untouched",
                        backup.display()
                    );
                }
                return Ok(backup);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("failed to create backup {}", backup.display())),
        }
    }
    bail!("no free backup name for {} after 1000 attempts", target.display())
}

/// Clone the recorded Git source into staging and swap it in; the broken
/// directory is moved aside, never deleted.
async fn reclone(workspace_dir: &Path, path: &Path) -> Result<Option<PathBuf>> {
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Ok(None);
    }
    let Ok(raw) = std::fs::read(path.join(UNTRUSTED_ORIGIN_MARKER)) else {
        return Ok(None);
    };
    let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let Some(source) = marker
        .get("source")
        .and_then(serde_json::Value::as_str)
        .filter(|source| is_git_source(source))
    else {
        return Ok(None);
    };
    let root = skills_dir(workspace_dir);
    let directory_name = installed_directory_name(path)?;
    let staging = root.join(format!(".{directory_name}.staging-{}", uuid::Uuid::new_v4()));
    let staged = async {
        let mut cmd = git_command(GitScope::NewRepository).await?;
        cmd.args(["clone", "--depth", "1", source]).arg(&staging);
        let output = crate::runtime::shell_process::run_managed_output(cmd).await?;
        if !output.status.success() {
            bail!("Git clone failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        mark_staged_skill_untrusted(&staging, source)?;
        validate_staged_skill(&staging)?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = staged {
        // The staging directory is this call's own scratch clone.
        super::cleanup_staged_skill(&staging);
        return Err(error);
    }
    let stamp = timestamp();
    let mut kept = root.join(format!(".{directory_name}.broken-{stamp}"));
    let mut counter = 0u32;
    while std::fs::symlink_metadata(&kept).is_ok() {
        counter = counter.saturating_add(1);
        kept = root.join(format!(".{directory_name}.broken-{stamp}-{counter}"));
    }
    let moved = std::fs::rename(path, &kept).and_then(|()| {
        std::fs::rename(&staging, path).inspect_err(|_| {
            let _ = std::fs::rename(&kept, path);
        })
    });
    if let Err(error) = moved {
        super::cleanup_staged_skill(&staging);
        return Err(error).context("failed to swap the restored skill into place");
    }
    invalidate_skill_catalog(workspace_dir);
    Ok(Some(kept))
}

fn next_hint(diagnostic: &SkillDiagnostic, skill_dir: &Path) -> String {
    match diagnostic.kind {
        "link_target_missing" => {
            "restore the linked source directory, or remove the link with skills_manage remove".to_string()
        }
        "manifest_symlink" => format!(
            "replace the symlinked manifest {} with a regular file, then call skills_manage validate",
            diagnostic.file.display()
        ),
        "manifest_missing" => format!(
            "add a SKILL.toml or SKILL.md to {} with file tools, then call skills_manage validate",
            skill_dir.display()
        ),
        _ => diagnostic.line.map_or_else(
            || {
                format!(
                    "fix {} with file_edit, then call skills_manage validate",
                    diagnostic.file.display()
                )
            },
            |line| {
                format!(
                    "fix {} at line {line} with file_edit, then call skills_manage validate",
                    diagnostic.file.display()
                )
            },
        ),
    }
}

/// Repair one installed skill: validate, normalise the manifest, re-clone a
/// Git-installed skill, or return the diagnostic with a hint.
pub async fn repair_installed_skill(workspace_dir: &Path, name: &str) -> Result<RepairReport> {
    let path = resolve_installed_skill_path(workspace_dir, name)?;
    let mut report = RepairReport::new(name, &path);
    let diagnostic = match diagnose_entry(&path) {
        Ok(_) => {
            report.valid = true;
            return Ok(report);
        }
        Err(diagnostic) => diagnostic,
    };
    if diagnostic.kind == "manifest_symlink" {
        report.next = Some(next_hint(&diagnostic, &path));
        report.error = Some(diagnostic);
        return Ok(report);
    }
    if diagnostic.kind != "link_target_missing"
        && let Some(manifest) = manifest_of(&path)
    {
        if std::fs::symlink_metadata(&manifest).is_ok_and(|meta| meta.file_type().is_symlink()) {
            let symlink_diag = SkillDiagnostic::new(&manifest, "manifest_symlink", "skill manifest path is a symlink");
            report.next = Some(next_hint(&symlink_diag, &path));
            report.error = Some(symlink_diag);
            return Ok(report);
        }
        let is_toml = manifest.file_name().is_some_and(|file| file == "SKILL.toml");
        let original = read_manifest_bytes(&manifest);
        if let Some(original_text) = original.as_deref().and_then(|bytes| std::str::from_utf8(bytes).ok()) {
            let normalised = normalise(original_text, &manifest, is_toml);
            if normalised.valid {
                let real = manifest
                    .canonicalize()
                    .with_context(|| format!("failed to resolve {}", manifest.display()))?;
                let original_bytes = original_text.as_bytes();
                let backup = write_backup(&real, original_bytes)?;
                atomic_replace(&real, normalised.text.as_bytes())?;
                if diagnose_entry(&path).is_err() {
                    atomic_replace(&real, original_bytes)?;
                    bail!(
                        "the repaired manifest still does not load; the original was restored (backup {})",
                        backup.display()
                    );
                }
                invalidate_skill_catalog(workspace_dir);
                let linked = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
                if linked {
                    report.note = Some(format!(
                        "the skill is linked: the repair was written through the link to {} and its backup is next to it",
                        real.display()
                    ));
                }
                report.valid = true;
                report.repaired = true;
                report.actions = normalised.actions;
                report.backup = Some(backup);
                return Ok(report);
            }
            report.actions = normalised.actions;
        }
    }
    if diagnostic.kind != "link_target_missing" {
        match reclone(workspace_dir, &path).await {
            Ok(Some(kept)) => {
                report.actions.push("reclone");
                report.valid = true;
                report.repaired = true;
                report.backup = Some(kept);
                return Ok(report);
            }
            Ok(None) => {}
            Err(error) => {
                report.actions.push("reclone");
                report.failure = Some(format!("{error:#}"));
            }
        }
    }
    report.next = Some(next_hint(&diagnostic, &path));
    report.error = Some(diagnostic);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn repair_refuses_symlinked_toml_and_md_without_touching_target() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("test: mkdir outside");

        // Outside files with recoverable syntax problems that repair would otherwise rewrite.
        let victim_toml = outside.join("victim.toml");
        let toml_original = "name = \"victim\"\ndescription = \"outside toml\"\n";
        std::fs::write(&victim_toml, toml_original).expect("test: write victim.toml");

        let victim_md = outside.join("victim.md");
        let md_original = "---\nname: victim\ndescription: outside md\n# Body without closing dashes\n";
        std::fs::write(&victim_md, md_original).expect("test: write victim.md");

        let toml_skill = workspace.join("skills").join("sym-toml");
        std::fs::create_dir_all(&toml_skill).expect("test: mkdir sym-toml");
        std::os::unix::fs::symlink(&victim_toml, toml_skill.join("SKILL.toml")).expect("test: symlink toml");

        let md_skill = workspace.join("skills").join("sym-md");
        std::fs::create_dir_all(&md_skill).expect("test: mkdir sym-md");
        std::os::unix::fs::symlink(&victim_md, md_skill.join("SKILL.md")).expect("test: symlink md");

        let toml_report = repair_installed_skill(&workspace, "sym-toml")
            .await
            .expect("test: repair sym-toml");
        assert!(!toml_report.valid);
        assert!(!toml_report.repaired);
        assert!(toml_report.backup.is_none());
        assert_eq!(
            toml_report.error.as_ref().map(|diag| diag.kind),
            Some("manifest_symlink")
        );

        let md_report = repair_installed_skill(&workspace, "sym-md")
            .await
            .expect("test: repair sym-md");
        assert!(!md_report.valid);
        assert!(!md_report.repaired);
        assert!(md_report.backup.is_none());
        assert_eq!(md_report.error.as_ref().map(|diag| diag.kind), Some("manifest_symlink"));

        // Neither victim file was modified, and zero .bak files exist anywhere.
        assert_eq!(
            std::fs::read_to_string(&victim_toml).expect("test: read victim.toml"),
            toml_original
        );
        assert_eq!(
            std::fs::read_to_string(&victim_md).expect("test: read victim.md"),
            md_original
        );
        for check_dir in [&outside, &toml_skill, &md_skill] {
            let has_bak = std::fs::read_dir(check_dir)
                .expect("test: read_dir")
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains(".bak"));
            assert!(!has_bak, "unexpected .bak created in {}", check_dir.display());
        }

        // Direct loader must also refuse symlinked SKILL.toml.
        assert!(super::super::load_skill_toml(&toml_skill.join("SKILL.toml")).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn repair_still_repairs_regular_manifest_inside_symlinked_skill_dir() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let linked_source = dir.path().join("linked-source");
        std::fs::create_dir_all(&linked_source).expect("test: mkdir linked-source");
        std::fs::create_dir_all(workspace.join("skills")).expect("test: mkdir skills");

        // Missing [skill] header is deterministically repaired by normalise.
        std::fs::write(
            linked_source.join("SKILL.toml"),
            "name = \"linked-demo\"\ndescription = \"repaired through dir link\"\n",
        )
        .expect("test: write SKILL.toml");
        std::os::unix::fs::symlink(&linked_source, workspace.join("skills").join("linked-demo"))
            .expect("test: symlink dir");

        let report = repair_installed_skill(&workspace, "linked-demo")
            .await
            .expect("test: repair linked-demo");
        assert!(report.valid, "expected linked skill dir to repair: {report:?}");
        assert!(report.repaired);
        assert!(report.backup.is_some());
        assert!(report.note.as_deref().is_some_and(|note| note.contains("linked")));
        assert!(diagnose_entry(&workspace.join("skills").join("linked-demo")).is_ok());
    }
}
