//! One `Source` per system-prompt segment. Each file holds the text of one
//! slot and nothing else.
mod context_handoff;
mod custom;
mod datetime;
mod delegated_role;
mod host_identity;
mod identity;
pub(crate) mod memory_index;
mod orchestration;
mod role_identity;
mod runtime;
mod safety;
mod skills;
mod task;
mod tool_evidence;
mod workspace;

pub use context_handoff::ContextHandoffSection;
pub(crate) use custom::CustomSection;
pub use datetime::DateTimeSection;
pub(crate) use delegated_role::DelegatedRoleSection;
pub use host_identity::set_share_host_identity;
pub(crate) use identity::IDENTITY_FILE_READ;
pub use identity::{BOOTSTRAP_MAX_CHARS, IdentitySection, SharedChannelIdentitySection, build_identity_prompt};
pub use orchestration::OrchestrationSection;
pub(crate) use orchestration::{
    ORCHESTRATION_CAPABILITY_SEARCH, ORCHESTRATION_COMPLEX_WORK, ORCHESTRATION_CONDITIONAL_CAPABILITIES,
    ORCHESTRATION_DISCOVERY, ORCHESTRATION_DISCOVERY_WITHOUT_SHELL, ORCHESTRATION_EXECUTE_WITH_TOOLS,
    ORCHESTRATION_LIFECYCLE, ORCHESTRATION_MEMORY, ORCHESTRATION_SCHEDULING,
};
pub(crate) use role_identity::RoleIdentitySection;
pub use runtime::RuntimeSection;
pub use safety::{FULL_AUTONOMY_SAFETY, SafetySection};
pub use skills::SkillsSection;
pub use task::TaskSection;
pub(crate) use task::{
    TASK_GUIDED_CALL_PROTOCOL, TASK_GUIDED_INSPECTION, TASK_GUIDED_USE_TOOLS, TASK_NATIVE_INSPECTION,
    TASK_NATIVE_INSPECTION_WITHOUT_TOOLS, TASK_NATIVE_USE_TOOLS,
};
pub use tool_evidence::ToolEvidenceSection;
pub(crate) use workspace::ConfiguredWorkspaceSection;
pub use workspace::WorkspaceSection;
