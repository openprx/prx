//! The workspace line and active project identity.
use crate::config::project_identity::{ProjectSessionAccess, RuntimeProjectContext};
use crate::context::layout::{PromptInputs, Segment, Slot, Source};
use anyhow::Result;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const MAX_PROJECT_INSTRUCTION_BYTES: usize = 64 * 1024;
const MAX_PROJECT_INSTRUCTION_CHARS: usize = 8_000;

pub struct WorkspaceSection;

pub(crate) struct ConfiguredWorkspaceSection {
    working_dir: PathBuf,
    project_id: Option<String>,
    runtime_project: Option<RuntimeProjectContext>,
}

impl ConfiguredWorkspaceSection {
    pub(crate) const fn new(working_dir: PathBuf, project_id: Option<String>) -> Self {
        Self {
            working_dir,
            project_id,
            runtime_project: None,
        }
    }

    pub(crate) fn with_runtime_project(mut self, runtime_project: Option<RuntimeProjectContext>) -> Self {
        self.runtime_project = runtime_project;
        self
    }
}

fn read_bounded_regular_file(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_PROJECT_INSTRUCTION_BYTES.saturating_add(1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > MAX_PROJECT_INSTRUCTION_CHARS {
        let end = trimmed
            .char_indices()
            .nth(MAX_PROJECT_INSTRUCTION_CHARS)
            .map_or(trimmed.len(), |(idx, _)| idx);
        let mut out = trimmed[..end].to_string();
        let _ = write!(
            out,
            "\n\n[... truncated at {MAX_PROJECT_INSTRUCTION_CHARS} chars \u{2014} use `read` for full file]"
        );
        Some(out)
    } else {
        Some(trimmed.to_string())
    }
}

fn append_workspace_organization_rules(text: &mut String, active_pid: Option<&str>) {
    let project_path_hint = active_pid.map_or_else(
        || "`projects/<project_id>/`".to_string(),
        |pid| format!("`projects/{pid}/` (`projects/<project_id>/`)"),
    );
    text.push_str(&format!(
        "\n\n### Workspace Organization\n\n\
         - Keep the PRX workspace root reserved for product entry/context files (`USER.md`, `TOOLS.md`, `HEARTBEAT.md`, `BOOTSTRAP.md`, `MEMORY.md`) and fixed directories (`identities/`, `skills/`, `memory/`, `sessions/`, `cron/`, `state/`, `projects/`, `docs/`, `artifacts/`, `tmp/`); never place ad hoc reports, handoffs, scripts, or scratch folders in the workspace root or runtime directories (`runtime/`, `workers/`, `self/`, `xin/`, `ramflux/`).\n\
         - Use {project_path_hint} for project documents, handoffs, and QA records (or the active project repository's established conventions), `docs/` for cross-project shared documents, `artifacts/` for final deliverables, and `tmp/` for temporary scratch files \u{2014} never mix scratch files with durable records or invent parallel directory trees.\n\
         - Explicit user-provided paths take precedence within authorized boundaries. Check existing paths and indexes first, maintain a single authoritative index per scope with stable project and version/build-traceable references, update existing documents in place rather than duplicating, coordinate concurrent writes with `expected_sha256` content-hash verification and shared task/write coordination when supported, apply the exact same rules in main and worker sessions, and keep legacy files readable in place (never automatically move, reorganize, or delete existing user files without preview and explicit user consent)."
    ));
}

fn render_workspace_segment(
    working_dir: &Path,
    project_id: Option<&str>,
    runtime_project: Option<&RuntimeProjectContext>,
    workspace_dir: &Path,
) -> Option<Segment> {
    let share_host = super::host_identity::share_host_identity();
    let shown_dir = if share_host {
        working_dir.display().to_string()
    } else {
        ".".to_string()
    };
    let active_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let mut text = format!("## Workspace\n\nWorking directory: `{shown_dir}`");

    if let Some(ctx) = runtime_project.filter(|c| c.access != ProjectSessionAccess::PersonalWorkspace) {
        let shown_project_root = if share_host {
            ctx.project_root.display().to_string()
        } else {
            ".".to_string()
        };
        let _ = write!(
            text,
            "\nProject name: `{}`\nProject root: `{shown_project_root}`",
            ctx.project_name
        );
        if let Some(pid) = active_pid.or(ctx.project_id.as_deref()) {
            let _ = write!(text, "\nProject ID: `{pid}`");
        }
        match ctx.access {
            ProjectSessionAccess::Trusted => {
                text.push_str("\nProject trust: `trusted`");
            }
            ProjectSessionAccess::ReadOnly => {
                text.push_str(
                    "\nProject trust: `read-only` (project instructions not loaded; read-only inspection only)",
                );
            }
            ProjectSessionAccess::PersonalWorkspace => {}
        }
        append_workspace_organization_rules(&mut text, active_pid);

        if ctx.access == ProjectSessionAccess::Trusted {
            for instruction_file in ["AGENTS.md", "CLAUDE.md"] {
                let candidate = ctx.project_root.join(instruction_file);
                if let Some(body) = read_bounded_regular_file(&candidate) {
                    let _ = write!(text, "\n\n### Project Instructions ({instruction_file})\n\n{body}");
                }
            }
            if let Some(pid) = active_pid.or(ctx.project_id.as_deref()) {
                let project_mem_path = workspace_dir.join("projects").join(pid).join("MEMORY.md");
                if let Some(mem_body) = read_bounded_regular_file(&project_mem_path) {
                    let _ = write!(text, "\n\n### Project Memory (projects/{pid}/MEMORY.md)\n\n{mem_body}");
                }
            }
        }
        return Segment::new(text);
    }

    if let Some(pid) = active_pid {
        text.push_str("\nProject ID: `");
        text.push_str(pid);
        text.push('`');
    }
    append_workspace_organization_rules(&mut text, active_pid);
    Segment::new(text)
}

impl Source for WorkspaceSection {
    fn slot(&self) -> Slot {
        Slot::Workspace
    }

    fn render(&self, inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        let inferred_cfg = crate::config::Config {
            workspace_dir: inputs.workspace_dir.to_path_buf(),
            ..crate::config::Config::default()
        };
        let pid = crate::config::project_identity::resolve_for_config(
            &inferred_cfg,
            crate::config::workspace_identity::ResolveMode::ReadOnly,
        )
        .ok()
        .flatten()
        .map(|identity| identity.project_id);
        Ok(render_workspace_segment(
            inputs.workspace_dir,
            pid.as_deref(),
            None,
            inputs.workspace_dir,
        ))
    }
}

impl Source for ConfiguredWorkspaceSection {
    fn slot(&self) -> Slot {
        Slot::Workspace
    }

    fn render(&self, inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        Ok(render_workspace_segment(
            &self.working_dir,
            self.project_id.as_deref(),
            self.runtime_project.as_ref(),
            inputs.workspace_dir,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ChatMessage;

    fn sample_inputs(workspace_dir: &Path) -> PromptInputs<'_> {
        PromptInputs {
            workspace_dir,
            model_name: "test-model",
            skills: &[],
            identity_config: None,
            bootstrap_max_chars: None,
            native_tools: true,
            autonomy: crate::security::AutonomyLevel::Full,
        }
    }

    #[test]
    fn workspace_section_renders_organization_rules_and_isolated_project_bindings() {
        let tmp = tempfile::tempdir().expect("test: tempdir");
        let inputs = sample_inputs(tmp.path());

        let base = WorkspaceSection
            .render(&inputs)
            .expect("test: render WorkspaceSection")
            .expect("test: non-empty segment")
            .text;
        assert!(
            base.contains("## Workspace\n\nWorking directory: `"),
            "missing Workspace header"
        );
        assert!(
            base.contains("### Workspace Organization"),
            "missing Workspace Organization section"
        );
        assert!(
            base.contains("`projects/<project_id>/`"),
            "missing generic project path template"
        );
        assert!(base.contains("`docs/`"), "missing docs directory rule");
        assert!(base.contains("`artifacts/`"), "missing artifacts directory rule");
        assert!(base.contains("`tmp/`"), "missing tmp directory rule");
        assert!(base.contains("`expected_sha256`"), "missing CAS concurrency guidance");
        assert!(
            base.contains("Explicit user-provided paths take precedence"),
            "missing explicit user path precedence rule"
        );
        assert!(
            base.contains("keep legacy files readable in place"),
            "missing legacy file preservation rule"
        );

        let alpha = ConfiguredWorkspaceSection::new(tmp.path().to_path_buf(), Some("proj-alpha".to_owned()))
            .render(&inputs)
            .expect("test: render alpha workspace")
            .expect("test: alpha segment")
            .text;
        let beta = ConfiguredWorkspaceSection::new(tmp.path().to_path_buf(), Some("proj-beta".to_owned()))
            .render(&inputs)
            .expect("test: render beta workspace")
            .expect("test: beta segment")
            .text;

        assert!(alpha.contains("Project ID: `proj-alpha`"), "alpha must bind Project ID");
        assert!(
            alpha.contains("`projects/proj-alpha/`"),
            "alpha must bind isolated project folder"
        );
        assert!(!alpha.contains("proj-beta"), "alpha must not leak beta project id");

        assert!(beta.contains("Project ID: `proj-beta`"), "beta must bind Project ID");
        assert!(
            beta.contains("`projects/proj-beta/`"),
            "beta must bind isolated project folder"
        );
        assert!(!beta.contains("proj-alpha"), "beta must not leak alpha project id");
    }

    #[test]
    fn workspace_section_leaks_no_literal_tool_names_under_empty_tool_fit() {
        let tmp = tempfile::tempdir().expect("test: tempdir");
        let inputs = sample_inputs(tmp.path());
        let rendered = ConfiguredWorkspaceSection::new(tmp.path().to_path_buf(), Some("proj-alpha".to_owned()))
            .render(&inputs)
            .expect("test: render workspace")
            .expect("test: workspace segment")
            .text;

        let mut messages = vec![ChatMessage::system(rendered.clone())];
        let changed = crate::agent::tool_mentions::fit_system_prompt_to_tools(&mut messages, &[]);
        assert!(
            !changed,
            "WorkspaceSection must be tool-agnostic and need no tool-mention stripping"
        );
        let fitted = &messages.first().expect("test: system message").content;
        assert_eq!(
            fitted, &rendered,
            "WorkspaceSection text must survive empty-tool fit unchanged"
        );

        for forbidden_tool in [
            "file_edit",
            "file_write",
            "file_read",
            "project_coord",
            "memory_store",
            "memory_recall",
            "memory_get",
            "memory_search",
            "sessions_spawn",
            "delegate",
            "shell",
            "capability_search",
        ] {
            assert!(
                !fitted.contains(forbidden_tool),
                "WorkspaceSection must not hardcode literal tool name `{forbidden_tool}`"
            );
        }
    }
}
