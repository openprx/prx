//! Fit the fixed system-prompt text to the final tool set of one request.
//!
//! The system prompt is compiled once per surface, before the turn knows which
//! tools it will publish: `allowed_tools`, `agentic = false`, the context-window
//! fit and request middleware all narrow the set later. The sections that name
//! a tool, or tell the model to use tools at all, keep each such sentence as a
//! literal of its own; this module removes (or rewrites) exactly those literals
//! when the request's final tool set cannot back them. With every named tool
//! present nothing matches, so the prompt is byte-identical to the compiled one.
//!
//! This only makes the text match what the request can call; it adds and
//! removes no capability.

use std::collections::HashSet;

use crate::agent::compaction::{CONTEXT_HANDOFF_LOOKUP, CONTEXT_HANDOFF_QUOTE_LOOKUP};
use crate::channels::{
    CHAT_PROFILE_UPDATE, CHAT_PROFILE_UPDATE_WITHOUT_MEMORY_STORE, STAY_SILENT_ADDRESSED, STAY_SILENT_UNADDRESSED,
};
use crate::context::sources::memory_index::{MEMORY_FILE_FOOTER_LOOKUP, STORE_INDEX_READ, STORE_INDEX_TRANSCRIPT};
use crate::context::sources::{
    IDENTITY_FILE_READ, ORCHESTRATION_CAPABILITY_SEARCH, ORCHESTRATION_COMPLEX_WORK,
    ORCHESTRATION_CONDITIONAL_CAPABILITIES, ORCHESTRATION_DISCOVERY, ORCHESTRATION_DISCOVERY_WITHOUT_SHELL,
    ORCHESTRATION_EXECUTE_WITH_TOOLS, ORCHESTRATION_LIFECYCLE, ORCHESTRATION_MEMORY, ORCHESTRATION_SCHEDULING,
    TASK_GUIDED_CALL_PROTOCOL, TASK_GUIDED_INSPECTION, TASK_GUIDED_USE_TOOLS, TASK_NATIVE_INSPECTION,
    TASK_NATIVE_INSPECTION_WITHOUT_TOOLS, TASK_NATIVE_USE_TOOLS,
};
use crate::providers::ChatMessage;
use crate::tools::ToolSpec;

/// [`MEMORY_FILE_FOOTER_LOOKUP`] when only `memory_search` is callable.
const MEMORY_FILE_FOOTER_SEARCH_ONLY: &str = " Use memory_search to read them.";
/// [`MEMORY_FILE_FOOTER_LOOKUP`] when only `memory_get` is callable.
const MEMORY_FILE_FOOTER_GET_ONLY: &str = " Use memory_get with the key to read them.";
/// [`STORE_INDEX_READ`] when only `memory_get` is callable.
const STORE_INDEX_READ_GET_ONLY: &str = " Read one in full with memory_get <key>.";
/// [`STORE_INDEX_READ`] when only `memory_recall` is callable.
const STORE_INDEX_READ_RECALL_ONLY: &str = " Search them with memory_recall.";
/// The prompt-guided inspection clause without its tool part.
const TASK_GUIDED_INSPECTION_WITHOUT_TOOLS: &str = ".";
/// [`ORCHESTRATION_COMPLEX_WORK`] without the delegation clause when neither
/// `sessions_spawn` nor `delegate` is exposed.
const ORCHESTRATION_COMPLEX_WORK_WITHOUT_DELEGATION: &str = "For complex work, use projects/topics and goals/steps when exposed; schedule and monitor recurring work when requested; use skills for specialist procedures; and audit the final result before completion.\n";

/// The names of the tools one request publishes.
struct FinalTools<'a> {
    names: HashSet<&'a str>,
}

impl<'a> FinalTools<'a> {
    fn new(tools: &'a [ToolSpec]) -> Self {
        Self {
            names: tools.iter().map(|spec| spec.name.as_str()).collect(),
        }
    }

    fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    fn has_memory_tool(&self) -> bool {
        self.names.iter().any(|name| name.starts_with("memory_"))
    }

    fn has_delegation_tool(&self) -> bool {
        self.has("sessions_spawn") || self.has("delegate")
    }
}

/// One literal of the fixed prompt and its replacement under a tool set;
/// `fit` returns `None` to keep the literal as it is.
struct Mention {
    text: &'static str,
    fit: fn(&FinalTools<'_>) -> Option<&'static str>,
}

/// Every literal the fit may touch, in the order the fit applies them. The
/// literals do not overlap, so the order only matters within one entry.
const MENTIONS: &[Mention] = &[
    Mention {
        text: TASK_NATIVE_USE_TOOLS,
        fit: drop_without_tools,
    },
    Mention {
        text: TASK_NATIVE_INSPECTION,
        fit: native_inspection,
    },
    Mention {
        text: TASK_GUIDED_USE_TOOLS,
        fit: drop_without_tools,
    },
    Mention {
        text: TASK_GUIDED_INSPECTION,
        fit: guided_inspection,
    },
    Mention {
        text: TASK_GUIDED_CALL_PROTOCOL,
        fit: drop_without_tools,
    },
    Mention {
        text: ORCHESTRATION_EXECUTE_WITH_TOOLS,
        fit: drop_without_tools,
    },
    Mention {
        text: ORCHESTRATION_COMPLEX_WORK,
        fit: orchestration_complex_work,
    },
    Mention {
        text: ORCHESTRATION_CONDITIONAL_CAPABILITIES,
        fit: drop_without_tools,
    },
    Mention {
        text: ORCHESTRATION_CAPABILITY_SEARCH,
        fit: drop_without_capability_search,
    },
    Mention {
        text: ORCHESTRATION_DISCOVERY,
        fit: orchestration_discovery,
    },
    Mention {
        text: ORCHESTRATION_MEMORY,
        fit: drop_without_memory_tool,
    },
    Mention {
        text: ORCHESTRATION_SCHEDULING,
        fit: drop_without_tools,
    },
    Mention {
        text: ORCHESTRATION_LIFECYCLE,
        fit: drop_without_tools,
    },
    Mention {
        text: IDENTITY_FILE_READ,
        fit: drop_without_file_read,
    },
    Mention {
        text: CONTEXT_HANDOFF_LOOKUP,
        fit: drop_without_history_lookup,
    },
    Mention {
        text: CONTEXT_HANDOFF_QUOTE_LOOKUP,
        fit: drop_without_history_lookup,
    },
    Mention {
        text: MEMORY_FILE_FOOTER_LOOKUP,
        fit: memory_file_footer,
    },
    Mention {
        text: STORE_INDEX_READ,
        fit: store_index_read,
    },
    Mention {
        text: STORE_INDEX_TRANSCRIPT,
        fit: drop_without_transcript_search,
    },
    Mention {
        text: CHAT_PROFILE_UPDATE,
        fit: chat_profile_update,
    },
    Mention {
        text: STAY_SILENT_ADDRESSED,
        fit: drop_without_stay_silent,
    },
    Mention {
        text: STAY_SILENT_UNADDRESSED,
        fit: drop_without_stay_silent,
    },
];

fn drop_without_tools(tools: &FinalTools<'_>) -> Option<&'static str> {
    tools.is_empty().then_some("")
}

fn drop_without(tools: &FinalTools<'_>, name: &str) -> Option<&'static str> {
    (!tools.has(name)).then_some("")
}

fn native_inspection(tools: &FinalTools<'_>) -> Option<&'static str> {
    tools.is_empty().then_some(TASK_NATIVE_INSPECTION_WITHOUT_TOOLS)
}

fn guided_inspection(tools: &FinalTools<'_>) -> Option<&'static str> {
    tools.is_empty().then_some(TASK_GUIDED_INSPECTION_WITHOUT_TOOLS)
}

fn drop_without_capability_search(tools: &FinalTools<'_>) -> Option<&'static str> {
    drop_without(tools, "capability_search")
}

fn orchestration_discovery(tools: &FinalTools<'_>) -> Option<&'static str> {
    if !tools.has("capability_search") {
        Some("")
    } else if !tools.has("shell") {
        Some(ORCHESTRATION_DISCOVERY_WITHOUT_SHELL)
    } else {
        None
    }
}

fn orchestration_complex_work(tools: &FinalTools<'_>) -> Option<&'static str> {
    if tools.is_empty() {
        Some("")
    } else if !tools.has_delegation_tool() {
        Some(ORCHESTRATION_COMPLEX_WORK_WITHOUT_DELEGATION)
    } else {
        None
    }
}

fn drop_without_memory_tool(tools: &FinalTools<'_>) -> Option<&'static str> {
    (!tools.has_memory_tool()).then_some("")
}

fn drop_without_file_read(tools: &FinalTools<'_>) -> Option<&'static str> {
    drop_without(tools, "file_read")
}

fn drop_without_history_lookup(tools: &FinalTools<'_>) -> Option<&'static str> {
    drop_without(tools, "transcript_history_lookup")
}

fn drop_without_transcript_search(tools: &FinalTools<'_>) -> Option<&'static str> {
    drop_without(tools, "transcript_search")
}

fn drop_without_stay_silent(tools: &FinalTools<'_>) -> Option<&'static str> {
    drop_without(tools, "stay_silent")
}

fn memory_file_footer(tools: &FinalTools<'_>) -> Option<&'static str> {
    match (tools.has("memory_search"), tools.has("memory_get")) {
        (true, true) => None,
        (true, false) => Some(MEMORY_FILE_FOOTER_SEARCH_ONLY),
        (false, true) => Some(MEMORY_FILE_FOOTER_GET_ONLY),
        (false, false) => Some(""),
    }
}

fn store_index_read(tools: &FinalTools<'_>) -> Option<&'static str> {
    match (tools.has("memory_get"), tools.has("memory_recall")) {
        (true, true) => None,
        (true, false) => Some(STORE_INDEX_READ_GET_ONLY),
        (false, true) => Some(STORE_INDEX_READ_RECALL_ONLY),
        (false, false) => Some(""),
    }
}

fn chat_profile_update(tools: &FinalTools<'_>) -> Option<&'static str> {
    match (tools.has("chat_profile_update"), tools.has("memory_store")) {
        (true, true) => None,
        (true, false) => Some(CHAT_PROFILE_UPDATE_WITHOUT_MEMORY_STORE),
        (false, _) => Some(""),
    }
}

/// Remove or rewrite, in every system message, the fixed literals the final
/// `tools` of this request cannot back. Returns whether any text changed.
///
/// Only system messages are touched; user, assistant and tool content is
/// never rewritten. With every named tool present no entry applies and the
/// messages are left untouched (no allocation, no scan).
pub(crate) fn fit_system_prompt_to_tools(messages: &mut [ChatMessage], tools: &[ToolSpec]) -> bool {
    let final_tools = FinalTools::new(tools);
    let fits: Vec<(&'static str, &'static str)> = MENTIONS
        .iter()
        .filter_map(|mention| (mention.fit)(&final_tools).map(|replacement| (mention.text, replacement)))
        .collect();
    if fits.is_empty() {
        return false;
    }
    let mut changed = false;
    for message in messages.iter_mut().filter(|message| message.role == "system") {
        for (text, replacement) in &fits {
            if message.content.contains(text) {
                message.content = message.content.replace(text, replacement);
                changed = true;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::layout::{PromptInputs, Source};
    use crate::context::sources::OrchestrationSection;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
        }
    }

    fn rendered_orchestration() -> String {
        let inputs = PromptInputs {
            workspace_dir: std::path::Path::new("/tmp"),
            model_name: "test-model",
            skills: &[],
            identity_config: None,
            bootstrap_max_chars: Some(1024),
            native_tools: true,
            autonomy: crate::security::AutonomyLevel::Full,
        };
        OrchestrationSection
            .render(&inputs)
            .expect("orchestration renders")
            .expect("orchestration segment")
            .text
    }

    #[test]
    fn strips_delegation_clause_when_delegation_tools_are_absent() {
        let mut messages = vec![ChatMessage::system(rendered_orchestration())];
        let tools = vec![spec("file_read"), spec("shell")];

        let changed = fit_system_prompt_to_tools(&mut messages, &tools);

        assert!(changed);
        let content = &messages.first().expect("test: system message").content;
        assert!(
            !content.contains("delegate independent work to sessions or agents when useful"),
            "delegation clause must be stripped when neither sessions_spawn nor delegate is exposed: {content}"
        );
        assert!(
            content.contains("For complex work, use projects/topics and goals/steps when exposed; schedule and monitor recurring work when requested;"),
            "surrounding orchestration guidance must remain intact: {content}"
        );
    }

    #[test]
    fn keeps_delegation_clause_when_sessions_spawn_or_delegate_is_present() {
        for delegation_tool in ["sessions_spawn", "delegate"] {
            let mut messages = vec![ChatMessage::system(rendered_orchestration())];
            let tools = vec![spec("file_read"), spec(delegation_tool)];

            fit_system_prompt_to_tools(&mut messages, &tools);

            assert!(
                messages
                    .first()
                    .expect("test: system message")
                    .content
                    .contains("delegate independent work to sessions or agents when useful"),
                "delegation clause should stay when `{delegation_tool}` is exposed"
            );
        }
    }

    #[test]
    fn drops_complex_work_sentence_when_no_tools_are_exposed() {
        let mut messages = vec![ChatMessage::system(rendered_orchestration())];

        let changed = fit_system_prompt_to_tools(&mut messages, &[]);

        assert!(changed);
        assert!(
            !messages
                .first()
                .expect("test: system message")
                .content
                .contains("For complex work,")
        );
    }
}
