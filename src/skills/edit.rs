//! Atomic in-place editing of installed workspace skills (`skills_manage action="edit"`).
//!
//! Only writable, non-symlinked, non-projected workspace skill directories may
//! be edited. Every updated manifest is validated in memory and on disk through
//! a staged temporary file before being renamed into place, so an invalid edit
//! never corrupts a working skill.

use super::{
    MAX_DESCRIPTION_BYTES, MAX_MANIFEST_BYTES, bounded_text, diagnose, installed_directory_name,
    invalidate_skill_catalog, load_skill_metadata, load_skill_toml, normalized_path, read_utf8_bounded,
    resolve_installed_skill_path, skill_from_toml_text, skills_dir,
};
use anyhow::{Context, Result, bail};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Edit an installed workspace skill's description and/or instructions
/// atomically. Requires at least one of `description` or `instructions`.
pub fn edit_installed_skill(
    workspace_dir: &Path,
    name: &str,
    description: Option<&str>,
    instructions: Option<&str>,
) -> Result<PathBuf> {
    let description = description.map(str::trim);
    let instructions = instructions.map(str::trim);
    if description.is_none() && instructions.is_none() {
        bail!("At least one of 'description' or 'instructions' must be provided");
    }
    if description.is_some_and(str::is_empty) {
        bail!("Skill description cannot be empty");
    }
    if instructions.is_some_and(str::is_empty) {
        bail!("Skill instructions cannot be empty");
    }

    let path = resolve_installed_skill_path(workspace_dir, name)?;
    let directory_name = installed_directory_name(&path)?;
    ensure_editable_skill_dir(workspace_dir, name, &path, &directory_name)?;

    let toml_path = path.join("SKILL.toml");
    let md_path = path.join("SKILL.md");
    let has_toml = std::fs::symlink_metadata(&toml_path).is_ok();
    let has_md = std::fs::symlink_metadata(&md_path).is_ok();
    if !has_toml && !has_md {
        bail!("Skill '{name}' has neither SKILL.toml nor SKILL.md and cannot be edited");
    }

    let mut staged_toml: Option<StagedFile> = None;
    let mut staged_md: Option<StagedFile> = None;

    let stage_result: Result<()> = (|| {
        if has_toml {
            if let Some(new_description) = description {
                ensure_editable_file(&toml_path, name, "SKILL.toml")?;
                let updated_toml = update_skill_toml_description(&toml_path, name, new_description)?;
                let staged = stage_file(&toml_path, updated_toml.as_bytes())?;
                if let Err(error) = load_skill_toml(&staged.temp) {
                    staged.discard();
                    return Err(error).with_context(|| format!("Edited SKILL.toml for '{name}' failed validation"));
                }
                staged_toml = Some(staged);
            }
            if let Some(new_instructions) = instructions {
                if has_md {
                    ensure_editable_file(&md_path, name, "SKILL.md")?;
                }
                let updated_md = format!("{new_instructions}\n");
                if u64::try_from(updated_md.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
                    bail!("Edited SKILL.md for '{name}' exceeds the {MAX_MANIFEST_BYTES}-byte limit");
                }
                if !diagnose::md_text_is_valid(&updated_md) {
                    bail!("Edited SKILL.md instructions for '{name}' have invalid frontmatter");
                }
                let staged = stage_file(&md_path, updated_md.as_bytes())?;
                if let Err(error) = load_skill_metadata(&staged.temp, &directory_name) {
                    staged.discard();
                    return Err(error).with_context(|| format!("Edited SKILL.md for '{name}' failed validation"));
                }
                staged_md = Some(staged);
            }
        } else {
            ensure_editable_file(&md_path, name, "SKILL.md")?;
            let existing = read_utf8_bounded(&md_path, MAX_MANIFEST_BYTES)?;
            let updated_md = update_skill_md(&existing, &directory_name, name, description, instructions)?;
            if u64::try_from(updated_md.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
                bail!("Edited SKILL.md for '{name}' exceeds the {MAX_MANIFEST_BYTES}-byte limit");
            }
            if !diagnose::md_text_is_valid(&updated_md) {
                bail!("Edited SKILL.md for '{name}' has invalid frontmatter");
            }
            let staged = stage_file(&md_path, updated_md.as_bytes())?;
            if let Err(error) = load_skill_metadata(&staged.temp, &directory_name) {
                staged.discard();
                return Err(error).with_context(|| format!("Edited SKILL.md for '{name}' failed validation"));
            }
            staged_md = Some(staged);
        }
        Ok(())
    })();

    if let Err(error) = stage_result {
        if let Some(staged) = staged_toml {
            staged.discard();
        }
        if let Some(staged) = staged_md {
            staged.discard();
        }
        return Err(error);
    }

    if let Some(staged) = staged_toml
        && let Err(error) = staged.commit()
    {
        if let Some(staged_md) = staged_md {
            staged_md.discard();
        }
        return Err(error);
    }
    if let Some(staged) = staged_md {
        staged.commit()?;
    }

    invalidate_skill_catalog(workspace_dir);
    Ok(path)
}

fn ensure_editable_skill_dir(workspace_dir: &Path, name: &str, path: &Path, directory_name: &str) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("Failed to inspect skill directory {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("Skill '{name}' is symlinked and cannot be edited in place");
    }
    if !meta.is_dir() {
        bail!("Skill '{name}' is not a directory and cannot be edited");
    }
    if meta.permissions().readonly() {
        bail!("Skill '{name}' directory is read-only and cannot be edited");
    }
    let root = normalized_path(&skills_dir(workspace_dir));
    let canonical = path
        .canonicalize()
        .with_context(|| format!("Failed to resolve skill directory {}", path.display()))?;
    if !canonical.starts_with(&root) {
        bail!("Skill '{name}' is outside the workspace skills directory and cannot be edited");
    }
    if super::lifecycle::is_projection_dir(workspace_dir, directory_name)
        .with_context(|| format!("Failed to inspect skill lifecycle state for '{name}'"))?
    {
        bail!("Skill '{name}' is a read-only lifecycle projection and cannot be edited in place");
    }
    Ok(())
}

fn ensure_editable_file(path: &Path, skill_name: &str, label: &str) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("Failed to inspect {label} for skill '{skill_name}'"))?;
    if meta.file_type().is_symlink() {
        bail!("Skill '{skill_name}' {label} is a symlink and cannot be edited in place");
    }
    if !meta.is_file() {
        bail!("Skill '{skill_name}' {label} is not a regular file and cannot be edited");
    }
    if meta.permissions().readonly() {
        bail!("Skill '{skill_name}' {label} is read-only and cannot be edited");
    }
    Ok(())
}

fn update_skill_toml_description(toml_path: &Path, name: &str, new_description: &str) -> Result<String> {
    let raw = read_utf8_bounded(toml_path, MAX_MANIFEST_BYTES)?;
    let mut table: toml::Table =
        toml::from_str(&raw).with_context(|| format!("Skill '{name}' SKILL.toml cannot be parsed; repair it first"))?;
    let skill_table = table
        .get_mut("skill")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| anyhow::anyhow!("Skill '{name}' SKILL.toml is missing [skill] table"))?;
    let bounded = bounded_text(new_description, MAX_DESCRIPTION_BYTES);
    skill_table.insert("description".to_string(), toml::Value::String(bounded));
    let rendered = toml::to_string_pretty(&table)?;
    if u64::try_from(rendered.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
        bail!("Edited SKILL.toml for '{name}' exceeds the {MAX_MANIFEST_BYTES}-byte limit");
    }
    skill_from_toml_text(&rendered, toml_path)
        .with_context(|| format!("Edited SKILL.toml for '{name}' failed validation"))?;
    Ok(rendered)
}

fn single_line_description(description: &str) -> String {
    let single_line = description.split_whitespace().collect::<Vec<_>>().join(" ");
    bounded_text(&single_line, MAX_DESCRIPTION_BYTES)
}

fn update_skill_md(
    existing: &str,
    directory_name: &str,
    name: &str,
    description: Option<&str>,
    instructions: Option<&str>,
) -> Result<String> {
    if let Some(after_open) = existing
        .strip_prefix("---\n")
        .or_else(|| existing.strip_prefix("---\r\n"))
    {
        return update_frontmatter_skill_md(after_open, name, description, instructions);
    }
    Ok(update_plain_skill_md(
        existing,
        directory_name,
        description,
        instructions,
    ))
}

fn update_frontmatter_skill_md(
    after_open: &str,
    name: &str,
    description: Option<&str>,
    instructions: Option<&str>,
) -> Result<String> {
    let Some(close_offset) = after_open.find("\n---") else {
        bail!("Skill '{name}' SKILL.md has unclosed frontmatter; repair it first");
    };
    let yaml_block = after_open
        .get(..close_offset)
        .context("Invalid SKILL.md frontmatter boundary")?;
    let after_close = after_open
        .get(close_offset + 4..)
        .context("Invalid SKILL.md body boundary")?;
    let existing_body = after_close
        .strip_prefix("\r\n")
        .or_else(|| after_close.strip_prefix('\n'))
        .unwrap_or(after_close);

    let updated_yaml = if let Some(new_description) = description {
        let bounded = bounded_text(new_description, MAX_DESCRIPTION_BYTES);
        let encoded = serde_json::to_string(&bounded)?;
        let replacement = format!("description: {encoded}");
        let mut replaced = false;
        let mut lines = Vec::new();
        for line in yaml_block.lines() {
            if !replaced && line.trim_start().starts_with("description:") {
                lines.push(replacement.clone());
                replaced = true;
            } else {
                lines.push(line.to_string());
            }
        }
        if !replaced {
            lines.push(replacement);
        }
        lines.join("\n")
    } else {
        yaml_block.lines().collect::<Vec<_>>().join("\n")
    };

    let updated_body = instructions.map_or_else(
        || existing_body.to_string(),
        |new_instructions| format!("\n{new_instructions}\n"),
    );

    Ok(format!("---\n{updated_yaml}\n---\n{updated_body}"))
}

fn update_plain_skill_md(
    existing: &str,
    directory_name: &str,
    description: Option<&str>,
    instructions: Option<&str>,
) -> String {
    let lines: Vec<&str> = existing.lines().collect();
    let heading_idx = lines.iter().position(|line| line.trim_start().starts_with('#'));
    let heading = heading_idx
        .and_then(|idx| lines.get(idx).copied())
        .map_or_else(|| format!("# {directory_name}"), str::to_owned);
    let desc_idx = lines
        .iter()
        .position(|line| !line.starts_with('#') && !line.trim().is_empty());

    match (description, instructions) {
        (Some(new_desc), Some(new_instr)) => {
            let desc = single_line_description(new_desc);
            format!("{heading}\n\n{desc}\n\n{new_instr}\n")
        }
        (Some(new_desc), None) => {
            let desc = single_line_description(new_desc);
            if let Some(idx) = desc_idx {
                let mut rebuilt: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
                if let Some(slot) = rebuilt.get_mut(idx) {
                    *slot = desc;
                }
                let mut out = rebuilt.join("\n");
                if existing.ends_with('\n') || !out.is_empty() {
                    out.push('\n');
                }
                out
            } else {
                let body = existing.trim();
                if body.is_empty() {
                    format!("{heading}\n\n{desc}\n")
                } else {
                    format!("{heading}\n\n{desc}\n\n{body}\n")
                }
            }
        }
        (None, Some(new_instr)) => {
            let existing_desc = desc_idx
                .and_then(|idx| lines.get(idx))
                .map(|line| line.trim())
                .filter(|line| !line.is_empty());
            existing_desc.map_or_else(
                || format!("{heading}\n\n{new_instr}\n"),
                |desc| format!("{heading}\n\n{desc}\n\n{new_instr}\n"),
            )
        }
        (None, None) => existing.to_string(),
    }
}

struct StagedFile {
    temp: PathBuf,
    target: PathBuf,
}

impl StagedFile {
    fn commit(self) -> Result<()> {
        std::fs::rename(&self.temp, &self.target).with_context(|| {
            let _ = std::fs::remove_file(&self.temp);
            format!("Failed to commit edited skill file {}", self.target.display())
        })
    }

    fn discard(self) {
        let _ = std::fs::remove_file(&self.temp);
    }
}

fn stage_file(target: &Path, bytes: &[u8]) -> Result<StagedFile> {
    let dir = target.parent().context("Skill manifest has no parent directory")?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .context("Skill manifest has no valid file name")?;
    let temp = dir.join(format!(".{file_name}.prx-edit-{}.tmp", uuid::Uuid::new_v4()));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match std::fs::symlink_metadata(target) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    bail!("Target manifest {} is a symlink", target.display());
                }
                std::fs::set_permissions(&temp, metadata.permissions())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("Failed to stage edited file {}", target.display()));
    }
    Ok(StagedFile {
        temp,
        target: target.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_refuses_oversized_skill_md_in_both_branches() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let oversized = "x".repeat(usize::try_from(MAX_MANIFEST_BYTES).expect("test: usize") + 10);

        // Branch 1: SKILL.toml + instructions -> SKILL.md
        let toml_skill = workspace.join("skills").join("toml-sized");
        std::fs::create_dir_all(&toml_skill).expect("test: mkdir toml-sized");
        std::fs::write(
            toml_skill.join("SKILL.toml"),
            "[skill]\nname = \"toml-sized\"\ndescription = \"ok\"\n",
        )
        .expect("test: write SKILL.toml");
        let err = edit_installed_skill(&workspace, "toml-sized", None, Some(&oversized))
            .expect_err("test: oversized SKILL.md must fail in has_toml branch");
        assert!(err.to_string().contains("exceeds"), "{err}");
        assert!(!toml_skill.join("SKILL.md").exists());

        // Branch 2: SKILL.md-only
        let md_skill = workspace.join("skills").join("md-sized");
        std::fs::create_dir_all(&md_skill).expect("test: mkdir md-sized");
        std::fs::write(
            md_skill.join("SKILL.md"),
            "---\nname: md-sized\ndescription: \"ok\"\n---\n\nInitial body.\n",
        )
        .expect("test: write SKILL.md");
        let err = edit_installed_skill(&workspace, "md-sized", None, Some(&oversized))
            .expect_err("test: oversized SKILL.md must fail in md-only branch");
        assert!(err.to_string().contains("exceeds"), "{err}");
        let kept = std::fs::read_to_string(md_skill.join("SKILL.md")).expect("test: read kept");
        assert!(kept.contains("Initial body."));
    }

    #[test]
    fn edit_preserves_crlf_yaml_frontmatter() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        let skill_dir = workspace.join("skills").join("crlf-skill");
        std::fs::create_dir_all(&skill_dir).expect("test: mkdir crlf-skill");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\r\nname: crlf-skill\r\ndescription: \"old desc\"\r\n---\r\n# Heading\r\nOld body.\r\n",
        )
        .expect("test: write CRLF SKILL.md");

        edit_installed_skill(&workspace, "crlf-skill", Some("new desc"), None).expect("test: edit description");
        let after_desc = std::fs::read_to_string(skill_dir.join("SKILL.md")).expect("test: read after desc");
        assert!(after_desc.starts_with("---\n"), "{after_desc:?}");
        assert!(after_desc.contains("name: crlf-skill\n"), "{after_desc:?}");
        assert!(
            after_desc.contains("description: \"new desc\"\n---\n"),
            "{after_desc:?}"
        );
        assert!(after_desc.contains("# Heading"), "{after_desc:?}");
        assert!(after_desc.contains("Old body."), "{after_desc:?}");

        edit_installed_skill(&workspace, "crlf-skill", None, Some("Updated instructions."))
            .expect("test: edit instructions");
        let after_instr = std::fs::read_to_string(skill_dir.join("SKILL.md")).expect("test: read after instr");
        assert!(
            after_instr.starts_with("---\nname: crlf-skill\ndescription: \"new desc\"\n---\n"),
            "{after_instr:?}"
        );
        assert!(after_instr.contains("Updated instructions."), "{after_instr:?}");
    }
}
