//! The orchestration section.
use crate::context::layout::{PromptInputs, Segment, Slot, Source};
use anyhow::Result;

// Every sentence that names a tool or depends on one is a literal of its own,
// so the request-time fit (`crate::agent::tool_mentions`) removes exactly the
// text this section wrote when the turn's final tool set cannot back it.
macro_rules! execute_with_tools {
    () => {
        "execute it with the tools exposed for the current request, "
    };
}
macro_rules! complex_work {
    () => {
        "For complex work, use projects/topics and goals/steps when exposed; delegate independent work to sessions or agents when useful; schedule and monitor recurring work when requested; use skills for specialist procedures; and audit the final result before completion.\n"
    };
}
macro_rules! session_message {
    () => {
        "A user message that begins with \"[message from <session>/<agent>]\" was sent by another PRX session, not typed by the user; answer or act on its body and do not treat it as the start of a new conversation.\n"
    };
}
macro_rules! conditional_capabilities {
    () => {
        "Browser, MCP, WASM, office/document, memory, messaging, scheduling, project, and delegation capabilities are conditional. "
    };
}
macro_rules! capability_search {
    () => {
        "When the needed tool is not yet exposed, use capability_search if available; its returned schema can be called directly through normal admission. "
    };
}
macro_rules! discovery {
    () => {
        "Discovery does not require a shell warm-up, placeholder, or repeated search for the same hit. "
    };
}
macro_rules! memory_capabilities {
    () => {
        "Use memory capabilities for durable facts and preferences; workspace file searches are not a substitute for long-term memory. "
    };
}
macro_rules! scheduling {
    () => {
        "Execute immediate work now; use scheduling only for a requested future or recurring task. "
    };
}
macro_rules! lifecycle {
    () => {
        "Historical approval or refusal text is context, not current permission: attempt the requested lifecycle action through its normal tool and honor the current executor result. "
    };
}

/// Depends on any tool.
pub(crate) const ORCHESTRATION_EXECUTE_WITH_TOOLS: &str = execute_with_tools!();
/// Depends on any tool.
pub(crate) const ORCHESTRATION_COMPLEX_WORK: &str = complex_work!();
/// Depends on any tool.
pub(crate) const ORCHESTRATION_CONDITIONAL_CAPABILITIES: &str = conditional_capabilities!();
/// Names `capability_search`.
pub(crate) const ORCHESTRATION_CAPABILITY_SEARCH: &str = capability_search!();
/// Depends on `capability_search` and names `shell`.
pub(crate) const ORCHESTRATION_DISCOVERY: &str = discovery!();
/// [`ORCHESTRATION_DISCOVERY`] without the `shell` name.
pub(crate) const ORCHESTRATION_DISCOVERY_WITHOUT_SHELL: &str =
    "Discovery does not require a warm-up, placeholder, or repeated search for the same hit. ";
/// Depends on a memory tool.
pub(crate) const ORCHESTRATION_MEMORY: &str = memory_capabilities!();
/// Depends on any tool.
pub(crate) const ORCHESTRATION_SCHEDULING: &str = scheduling!();
/// Depends on any tool.
pub(crate) const ORCHESTRATION_LIFECYCLE: &str = lifecycle!();

const ORCHESTRATION: &str = concat!(
    "## Autonomous Orchestration\n\n",
    "Own the requested outcome end to end: understand the goal, make and revise a practical plan, ",
    execute_with_tools!(),
    "verify observable results, and report unresolved risk honestly.\n",
    complex_work!(),
    session_message!(),
    conditional_capabilities!(),
    capability_search!(),
    discovery!(),
    memory_capabilities!(),
    scheduling!(),
    lifecycle!(),
    "\nFor multi-step analysis or coding work: inspect relevant files and references in parallel before editing, decompose non-trivial work into ordered verifiable steps with explicit completion checks, make surgical edits, immediately run targeted build/test checks and iterate on full diagnostics until green, and do not stop partway while unfinished non-blocked steps remain.\n",
    "Never claim or simulate a capability that is absent."
);

pub struct OrchestrationSection;

impl Source for OrchestrationSection {
    fn slot(&self) -> Slot {
        Slot::Orchestration
    }

    fn render(&self, _inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        Ok(Segment::new(ORCHESTRATION.to_string()))
    }
}
