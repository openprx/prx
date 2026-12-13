use crate::config::Config;

pub(crate) fn build_runtime_system_prompt(
    config: &Config,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
) -> String {
    let mut builder = main_builder(crate::agent::prompt::SystemPromptBuilder::with_defaults(), config);
    if config.is_external_project_session() {
        builder = builder.without_memory_md();
    }
    build_runtime_system_prompt_with(builder, config, model_name, skills, native_tools)
}

/// Build every delegated child's execution contract with the same runtime
/// sections as chat, followed by its role and tool-evidence requirements.
/// The caller supplies the child's workspace and sealed autonomy in `config`;
/// the runtime safety section renders the Full sentence exactly once.
/// `skills_selection` is the named agent's `skills` list (`None` for a child
/// of no named agent, or one without a list): it narrows only the skills the
/// prompt advertises.
pub(crate) fn build_delegated_system_prompt(
    config: &Config,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
    delegated_prompt: &str,
    skills_selection: Option<&[String]>,
) -> String {
    let mut builder = crate::agent::prompt::SystemPromptBuilder::with_defaults().with_delegated_role(delegated_prompt);
    if config.is_external_project_session() {
        builder = builder.without_memory_md();
    }
    let skills = crate::skills::agent_selection::advertised(skills, skills_selection);
    build_runtime_system_prompt_with(builder, config, model_name, &skills, native_tools)
}

/// Who a named agent's root turn runs as: its name (which selects its
/// sub-agent section), its composed identity text and its skills selection
/// (`agents.<name>.skills`; `None` advertises every skill the surface does).
pub(crate) struct NamedAgentRole<'a> {
    pub name: &'a str,
    pub identity: &'a str,
    pub skills: Option<&'a [String]>,
}

/// The system prompt of a named agent: the standard sections at the agent's
/// own effective `autonomy`, with the agent's composed identity text in the
/// identity slot in place of the main persona, and the agent's sub-agents.
pub(crate) fn build_named_agent_system_prompt(
    config: &Config,
    autonomy: crate::security::AutonomyLevel,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
    role: &NamedAgentRole<'_>,
) -> String {
    let builder = crate::agent::sub_agents::with_sub_agents(
        crate::agent::prompt::SystemPromptBuilder::with_defaults().with_role_identity(role.identity),
        config,
        role.name,
    );
    let skills = crate::skills::agent_selection::advertised(skills, role.skills);
    build_prompt_at_level(builder, config, autonomy, model_name, &skills, native_tools)
}

/// The system prompt of an interactive chat session. In a build whose chat
/// turns run through the reducer driver (`terminal-tui`), every assistant
/// turn is replayed with its tool evidence, so the prompt states what the
/// evidence marker is ([`crate::agent::tool_evidence::TOOL_EVIDENCE_PROMPT_RULE`]),
/// and a context handoff is replayed compactly, so the prompt states what a
/// handoff means and how earlier turns are looked up
/// ([`crate::agent::compaction::CONTEXT_HANDOFF_PROMPT_RULE`]).
/// The paragraphs are fixed text: they never change the prompt between turns,
/// and they are part of the system message every budget estimate counts.
pub(crate) fn build_chat_system_prompt(
    config: &Config,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
) -> String {
    // The handoff rule is part of the shared defaults; only the tool-evidence
    // rule is specific to the reducer-driven terminal chat.
    #[cfg(feature = "terminal-tui")]
    let mut builder = crate::agent::prompt::SystemPromptBuilder::with_defaults().with_tool_evidence_rule();
    #[cfg(not(feature = "terminal-tui"))]
    let mut builder = crate::agent::prompt::SystemPromptBuilder::with_defaults();
    if config.is_external_project_session() {
        builder = builder.without_memory_md();
    }
    build_runtime_system_prompt_with(main_builder(builder, config), config, model_name, skills, native_tools)
}

/// Main's builder: `builder` plus the section listing Main's sub-agents (the
/// enabled named agents with `parent = "main"`), when there are any. Every
/// surface that builds Main's prompt goes through here or calls it directly.
pub(crate) fn main_builder(
    builder: crate::agent::prompt::SystemPromptBuilder,
    config: &Config,
) -> crate::agent::prompt::SystemPromptBuilder {
    crate::agent::sub_agents::with_sub_agents(builder, config, crate::config::agent_name::MAIN_AGENT_NAME)
}

fn build_runtime_system_prompt_with(
    builder: crate::agent::prompt::SystemPromptBuilder,
    config: &Config,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
) -> String {
    build_prompt_at_level(builder, config, config.autonomy.level, model_name, skills, native_tools)
}

fn build_prompt_at_level(
    builder: crate::agent::prompt::SystemPromptBuilder,
    config: &Config,
    autonomy: crate::security::AutonomyLevel,
    model_name: &str,
    skills: &[crate::skills::Skill],
    native_tools: bool,
) -> String {
    let bootstrap_max_chars = if config.agent.compact_context { Some(6000) } else { None };
    let tiering = config
        .tool_tiering
        .at_level(autonomy, config.autonomy.evaluation_sandbox);
    let skills = if crate::tools::capability::policy::core_dependency_is_available("skill_read", &tiering) {
        skills
    } else {
        &[]
    };
    let mut builder = builder.with_runtime_project_context(
        config.effective_working_dir().to_path_buf(),
        config.active_project_id(),
        config.runtime_project_context.clone(),
    );
    if let Ok(Some(lesson_block)) =
        crate::self_system::evolution::render_lesson_context(&config.workspace_dir, &["global"], 8, 2400)
    {
        builder = builder.add_section(Box::new(LearnedLessonsSection { text: lesson_block }));
    }
    if let Ok(Some(plan_block)) = crate::tools::task_plan::render_active_plan_checkpoint(&config.workspace_dir, 2000) {
        builder = builder.add_section(Box::new(ActivePlanSection { text: plan_block }));
    }
    crate::channels::build_system_prompt_with_builder(
        builder,
        &config.workspace_dir,
        model_name,
        skills,
        Some(&config.identity),
        bootstrap_max_chars,
        native_tools,
        autonomy,
    )
}

struct LearnedLessonsSection {
    text: String,
}

impl crate::agent::prompt::PromptSection for LearnedLessonsSection {
    fn name(&'_ self) -> &'_ str {
        "learned_operational_lessons"
    }

    fn build(&'_ self, _inputs: &'_ crate::agent::prompt::PromptContext<'_>) -> anyhow::Result<String> {
        Ok(self.text.clone())
    }
}

struct ActivePlanSection {
    text: String,
}

impl crate::agent::prompt::PromptSection for ActivePlanSection {
    fn name(&'_ self) -> &'_ str {
        "active_autonomous_task_plan"
    }

    fn build(&'_ self, _inputs: &'_ crate::agent::prompt::PromptContext<'_>) -> anyhow::Result<String> {
        Ok(self.text.clone())
    }
}

#[path = "turn_tests/runtime_prompt.rs"]
mod tests;

/// Remove the generated lazy-skill section when its live reader cannot be
/// admitted. Only system metadata is affected; user and tool data stay intact.
pub(crate) fn suppress_unreadable_skill_metadata(messages: &mut [crate::providers::ChatMessage]) {
    for message in messages.iter_mut().filter(|message| message.role == "system") {
        while let Some(start) = message.content.find("## Available Skills\n") {
            let Some(end) = message.content[start..].find("</available_skills>") else {
                break;
            };
            message
                .content
                .replace_range(start..start + end + "</available_skills>".len(), "");
        }
    }
}
