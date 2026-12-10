//! The sub-agent section of a parent's system prompt (PRX-120). A parent is
//! Main or a top-level named agent; its sub-agents are the enabled named
//! agents whose `parent` names it. The section is a pure function of the
//! config, sorted by name, so it is stable across the turns of a session and
//! keeps the provider's cacheable prefix. It only informs the model: it grants
//! nothing and narrows nothing (any agent may start any named agent).
use crate::agent::prompt::{PromptContext, PromptSection, SystemPromptBuilder};
use crate::config::Config;

/// The name recorded in the prompt provenance.
const SECTION_NAME: &str = "sub_agents";

/// The most bytes of an agent's description the section renders.
const DESCRIPTION_MAX_BYTES: usize = 512;

/// The tool the section tells the model to call.
const SPAWN_TOOL: &str = "sessions_spawn";

struct SubAgentsSection {
    text: String,
    tool_tiering: crate::config::ToolTieringConfig,
    evaluation_sandbox: bool,
}

impl PromptSection for SubAgentsSection {
    fn name(&self) -> &str {
        SECTION_NAME
    }

    /// Empty (so the section is left out) when `sessions_spawn` is not
    /// available to the turn, decided as the skills section decides for
    /// `skill_read`: from the turn's autonomy and the tool tiering.
    fn build(&self, ctx: &PromptContext<'_>) -> anyhow::Result<String> {
        let tiering = self.tool_tiering.at_level(ctx.autonomy, self.evaluation_sandbox);
        if crate::tools::capability::policy::core_dependency_is_available(SPAWN_TOOL, &tiering) {
            Ok(self.text.clone())
        } else {
            Ok(String::new())
        }
    }
}

/// `builder` with the sub-agent section of `parent` (`"main"` for Main, or a
/// named agent's name) when that parent has at least one enabled sub-agent.
/// Without one the builder is returned unchanged, so the prompt and its
/// section manifest stay exactly as they were.
pub(crate) fn with_sub_agents(builder: SystemPromptBuilder, config: &Config, parent: &str) -> SystemPromptBuilder {
    match section_text(config, parent) {
        Some(text) => builder.add_section(Box::new(SubAgentsSection {
            text,
            tool_tiering: config.tool_tiering.clone(),
            evaluation_sandbox: config.autonomy.evaluation_sandbox,
        })),
        None => builder,
    }
}

/// `text` on one line: control characters other than whitespace removed and
/// every run of whitespace collapsed to one space.
fn one_line(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || ch.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` cut to at most `max` bytes on a char boundary (no ellipsis).
fn cut_at(mut text: String, max: usize) -> String {
    if text.len() > max {
        let end = text
            .char_indices()
            .map(|(index, _)| index)
            .take_while(|index| *index <= max)
            .last()
            .unwrap_or(0);
        text.truncate(end);
    }
    text
}

/// The section text, or `None` when `parent` has no enabled sub-agent.
fn section_text(config: &Config, parent: &str) -> Option<String> {
    let mut entries = config
        .agents
        .iter()
        .filter(|(_, agent)| agent.enabled && agent.parent.as_deref() == Some(parent))
        .map(|(name, agent)| {
            let description = agent
                .profile
                .as_ref()
                .and_then(|profile| profile.description.as_deref())
                .map(one_line)
                .map(|text| cut_at(text, DESCRIPTION_MAX_BYTES))
                .filter(|text| !text.is_empty());
            (name.as_str(), one_line(name), description)
        })
        .filter(|(_, shown, _)| !shown.is_empty())
        .collect::<Vec<_>>();
    if entries.is_empty() {
        return None;
    }
    entries.sort_unstable_by(|left, right| left.0.cmp(right.0));
    let mut text = String::from(
        "## Sub-agents\n\nThese named agents are your sub-agents. Start one with `sessions_spawn` \
         (`\"action\": \"spawn\"`, `\"agent\": \"<name>\"`, `\"task\": \"...\"`) when its work fits the task.\n",
    );
    for (_, name, description) in entries {
        text.push_str("\n- ");
        text.push_str(&name);
        if let Some(description) = description {
            text.push_str(": ");
            text.push_str(&description);
        }
    }
    Some(text)
}
