//! The workspace line and active project identity.
use crate::context::layout::{PromptInputs, Segment, Slot, Source};
use anyhow::Result;
use std::path::{Path, PathBuf};

pub struct WorkspaceSection;

pub(crate) struct ConfiguredWorkspaceSection {
    working_dir: PathBuf,
    project_id: Option<String>,
}

impl ConfiguredWorkspaceSection {
    pub(crate) const fn new(working_dir: PathBuf, project_id: Option<String>) -> Self {
        Self {
            working_dir,
            project_id,
        }
    }
}

fn render_workspace_segment(working_dir: &Path, project_id: Option<&str>) -> Option<Segment> {
    let shown_dir = if super::host_identity::share_host_identity() {
        working_dir.display().to_string()
    } else {
        ".".to_string()
    };
    let active_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let mut text = format!("## Workspace\n\nWorking directory: `{shown_dir}`");
    if let Some(pid) = active_pid {
        text.push_str("\nProject ID: `");
        text.push_str(pid);
        text.push('`');
    }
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
        Ok(render_workspace_segment(inputs.workspace_dir, pid.as_deref()))
    }
}

impl Source for ConfiguredWorkspaceSection {
    fn slot(&self) -> Slot {
        Slot::Workspace
    }

    fn render(&self, _inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        Ok(render_workspace_segment(&self.working_dir, self.project_id.as_deref()))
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
