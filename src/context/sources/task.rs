//! The task section.
use crate::context::layout::{PromptInputs, Segment, Slot, Source};
use anyhow::Result;

// The tool-use sentences are literals of their own so the request-time fit
// (`crate::agent::tool_mentions`) removes exactly the text this section wrote
// when the turn's final tool set cannot back it.
macro_rules! native_use_tools {
    () => {
        " Use tools when the request requires action (running commands, reading files, etc.)."
    };
}
macro_rules! native_inspection {
    () => {
        "Use read-only inspection if current facts are needed; do not start"
    };
}
macro_rules! guided_use_tools {
    () => {
        " Use tools when the request requires action."
    };
}
macro_rules! guided_inspection {
    () => {
        "; use read-only inspection if current facts are needed."
    };
}
macro_rules! guided_call_protocol {
    () => {
        "\nCall the tool when you need to act, in the format the tool-use protocol above specifies."
    };
}

/// Native branch: the sentence that tells the model to use tools.
pub(crate) const TASK_NATIVE_USE_TOOLS: &str = native_use_tools!();
/// Native branch: the inspection clause, which needs a tool to inspect with.
pub(crate) const TASK_NATIVE_INSPECTION: &str = native_inspection!();
/// The native inspection clause without its tool part.
pub(crate) const TASK_NATIVE_INSPECTION_WITHOUT_TOOLS: &str = "Do not start";
/// Prompt-guided branch: the sentence that tells the model to use tools.
pub(crate) const TASK_GUIDED_USE_TOOLS: &str = guided_use_tools!();
/// Prompt-guided branch: the inspection clause.
pub(crate) const TASK_GUIDED_INSPECTION: &str = guided_inspection!();
/// Prompt-guided branch: the pointer to the tool-use protocol.
pub(crate) const TASK_GUIDED_CALL_PROTOCOL: &str = guided_call_protocol!();

const NATIVE_TASK: &str = concat!(
    "## Your Task\n\n",
    "When the user sends a message, respond naturally.",
    native_use_tools!(),
    "\nFor questions, explanations, or follow-ups about prior messages, answer directly from conversation context — do NOT ask the user to repeat themselves.\n",
    "A question about whether a capability is available does not itself request a demonstration. ",
    native_inspection!(),
    " a task or change state unless requested. An indirect request to perform an action still requires action.\n",
    "Do NOT: summarize this configuration unprompted or output step-by-step meta-commentary."
);

const GUIDED_TASK: &str = concat!(
    "## Your Task\n\n",
    "Respond naturally.",
    guided_use_tools!(),
    " A question about whether a capability is available does not itself request a demonstration",
    guided_inspection!(),
    " Do not start a task or change state unless requested. An indirect request to perform an action still requires action.\n",
    "Do NOT: summarize this configuration unprompted or respond with meta-commentary.",
    guided_call_protocol!()
);

pub struct TaskSection;

impl Source for TaskSection {
    fn slot(&self) -> Slot {
        Slot::Task
    }

    /// Neither branch names a call syntax.
    ///
    /// `inputs.native_tools` is computed once, far from the request, at a mode
    /// fixed to `Streaming`, while the agent loop recomputes the same question
    /// per turn at the mode the turn runs in. The two can disagree, and a
    /// grammar sentence here would then be sent alongside the `tools` array —
    /// the one place PRX could contradict itself about how to call a tool. The
    /// canonical protocol in `crate::tools::prompt` is gated on the loop's own
    /// flag and already says everything this sentence said, so this section
    /// states the task and leaves syntax to the one owner of it.
    fn render(&self, inputs: &PromptInputs<'_>) -> Result<Option<Segment>> {
        let text = if inputs.native_tools { NATIVE_TASK } else { GUIDED_TASK };
        Ok(Segment::new(text.to_string()))
    }
}
