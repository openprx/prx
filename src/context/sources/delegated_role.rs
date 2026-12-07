//! The role and execution contract a delegated child appends to the standard
//! sections.
use crate::context::layout::{PromptInputs, Segment, Slot, Source};
use anyhow::Result;

pub(crate) struct DelegatedRoleSection {
    role: String,
}

impl DelegatedRoleSection {
    pub(crate) fn new(role: &str) -> Self {
        Self { role: role.to_owned() }
    }
}

impl Source for DelegatedRoleSection {
    fn slot(&self) -> Slot {
        Slot::DelegatedRole
    }

    fn render(&self, _inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        let role = &self.role;
        Ok(Segment::new(format!(
            "## Delegated Agent Instructions\n\n\
             {role}\n\n\
             ## Leaf Worker Execution Contract\n\n\
             This session is a delegated leaf worker (depth 1). Delegation tools (`sessions_spawn`, `delegate`) are intentionally unavailable at depth 1 by design so delegated work terminates cleanly. \
             Never treat the absence of delegation tools as a dispatch failure, missing permission, or reason to refuse the task. \
             Parent orchestrator delegation rules in shared workspace files do not apply to leaf workers; execute the assigned task directly using the authorized tools exposed to this session.\n\n\
             ## Execution Integrity\n\n\
             When the delegated task requires reading, writing, running, or verifying files, perform those operations with the provided tools before reporting completion. Never claim that a file, command, or check succeeded unless the corresponding tool actually produced the result."
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::layout::PromptInputs;

    #[test]
    fn renders_leaf_worker_framing_without_treating_absent_delegation_as_failure() {
        let section = DelegatedRoleSection::new("Verify repository files.");
        let inputs = PromptInputs {
            workspace_dir: std::path::Path::new("/tmp"),
            model_name: "test-model",
            skills: &[],
            identity_config: None,
            bootstrap_max_chars: Some(1024),
            native_tools: true,
            autonomy: crate::security::AutonomyLevel::Full,
        };
        let rendered = section
            .render(&inputs)
            .expect("delegated role renders")
            .expect("delegated role segment");
        let text = &rendered.text;
        assert!(text.contains("## Delegated Agent Instructions"));
        assert!(text.contains("Verify repository files."));
        assert!(text.contains("delegated leaf worker (depth 1)"));
        assert!(text.contains("sessions_spawn"));
        assert!(text.contains("delegate"));
        assert!(text.contains("intentionally unavailable"));
        assert!(text.contains("Never treat the absence of delegation tools as a dispatch failure"));
        assert!(text.contains("Parent orchestrator delegation rules in shared workspace files do not apply"));
        assert!(text.contains("execute the assigned task directly"));
        assert!(text.contains("## Execution Integrity"));
    }
}
