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
    let mut text = format!("## Workspace\n\nWorking directory: `{shown_dir}`");
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str(&format!("\nProject ID: `{pid}`"));
    }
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
