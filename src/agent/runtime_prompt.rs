use std::path::Path;

use crate::config::Config;

const CODE_WORKSPACE_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "tsconfig.json",
    "src",
];

fn is_code_workspace(working_dir: &Path) -> bool {
    CODE_WORKSPACE_MARKERS
        .iter()
        .any(|marker| working_dir.join(marker).exists())
}

/// Select the evolution lesson domains to recall for the current runtime session.
///
/// Always includes `"global"` and `"runtime"`, and adds `"coding"` when the active
/// working directory looks like a code repository/workspace or when coding tools
/// are active.
pub(crate) fn select_lesson_query_domains(working_dir: &Path, native_tools: bool) -> Vec<&'static str> {
    let mut domains = vec!["global", "runtime"];
    if native_tools || is_code_workspace(working_dir) {
        domains.push("coding");
    }
    domains
}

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
    let effective_working_dir = config.effective_working_dir();
    let mut builder = builder.with_runtime_project_context(
        effective_working_dir.to_path_buf(),
        config.active_project_id(),
        config.runtime_project_context.clone(),
    );
    let coding_tools_active = native_tools
        && ["file_edit", "shell", "build_diagnostics", "git_inspect"]
            .iter()
            .any(|tool| crate::tools::capability::policy::core_dependency_is_available(tool, &tiering));
    let lesson_domains = select_lesson_query_domains(effective_working_dir, coding_tools_active);
    if let Ok(Some(lesson_block)) =
        crate::self_system::evolution::render_lesson_context(&config.workspace_dir, &lesson_domains, 8, 2400)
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod lesson_domain_tests {
    use super::*;
    use crate::self_system::evolution::lessons::{LessonSource, RecordLessonInput, record_lesson};
    use tempfile::TempDir;

    #[test]
    fn select_lesson_query_domains_detects_code_workspace_and_tool_availability() {
        let plain = TempDir::new().expect("test: plain tempdir");
        assert_eq!(
            select_lesson_query_domains(plain.path(), false),
            vec!["global", "runtime"]
        );
        assert_eq!(
            select_lesson_query_domains(plain.path(), true),
            vec!["global", "runtime", "coding"]
        );

        let repo = TempDir::new().expect("test: repo tempdir");
        std::fs::write(repo.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("test: write Cargo.toml");
        assert_eq!(
            select_lesson_query_domains(repo.path(), false),
            vec!["global", "runtime", "coding"]
        );
    }

    #[test]
    fn session_restart_recalls_coding_and_runtime_lessons_and_isolates_unrelated_domains() {
        let workspace = TempDir::new().expect("test: workspace tempdir");
        std::fs::write(workspace.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n")
            .expect("test: write Cargo.toml");

        let mut config = Config::default();
        config.workspace_dir = workspace.path().to_path_buf();

        // Zero-overhead baseline before any lessons.json exists: byte-identical across calls.
        let baseline_a = build_runtime_system_prompt(&config, "test-model", &[], true);
        let baseline_b = build_runtime_system_prompt(&config, "test-model", &[], true);
        assert_eq!(baseline_a, baseline_b);
        assert!(!baseline_a.contains("## Learned Operational Lessons"));

        // Session 1 records a coding recovery lesson, a runtime lesson, and an unrelated billing lesson.
        record_lesson(
            workspace.path(),
            &RecordLessonInput {
                scope_tag: "coding".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "running cargo check after feature edits".to_string(),
                guidance: "verify no-default-features alongside all-targets".to_string(),
                evidence_id: Some("ep-session1-coding".to_string()),
                ttl_days: Some(30),
            },
        )
        .expect("test: record coding lesson");
        record_lesson(
            workspace.path(),
            &RecordLessonInput {
                scope_tag: "runtime".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "calling local webhook".to_string(),
                guidance: "inspect connection status before retrying".to_string(),
                evidence_id: Some("ep-session1-runtime".to_string()),
                ttl_days: Some(30),
            },
        )
        .expect("test: record runtime lesson");
        record_lesson(
            workspace.path(),
            &RecordLessonInput {
                scope_tag: "billing".to_string(),
                source: LessonSource::Manual,
                trigger: "closing monthly ledger".to_string(),
                guidance: "never-leak-billing-guidance".to_string(),
                evidence_id: None,
                ttl_days: Some(30),
            },
        )
        .expect("test: record billing lesson");

        // Simulated restart / Session 2 in the coding workspace recalls coding + runtime,
        // and does not leak unrelated billing lessons.
        let mut session2_config = Config::default();
        session2_config.workspace_dir = workspace.path().to_path_buf();
        let session2_prompt = build_runtime_system_prompt(&session2_config, "test-model", &[], true);
        assert!(session2_prompt.contains("## Learned Operational Lessons"));
        assert!(session2_prompt.contains("verify no-default-features alongside all-targets"));
        assert!(session2_prompt.contains("inspect connection status before retrying"));
        assert!(!session2_prompt.contains("never-leak-billing-guidance"));

        // Non-coding workspace with native_tools=false recalls runtime lessons without coding/billing.
        let plain_workspace = TempDir::new().expect("test: plain workspace tempdir");
        record_lesson(
            plain_workspace.path(),
            &RecordLessonInput {
                scope_tag: "coding".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "editing rust crate".to_string(),
                guidance: "coding-only-guidance".to_string(),
                evidence_id: None,
                ttl_days: Some(30),
            },
        )
        .expect("test: record plain coding lesson");
        record_lesson(
            plain_workspace.path(),
            &RecordLessonInput {
                scope_tag: "runtime".to_string(),
                source: LessonSource::RetryRecovery,
                trigger: "running tool call".to_string(),
                guidance: "runtime-session-guidance".to_string(),
                evidence_id: None,
                ttl_days: Some(30),
            },
        )
        .expect("test: record plain runtime lesson");
        let mut plain_config = Config::default();
        plain_config.workspace_dir = plain_workspace.path().to_path_buf();
        let plain_prompt = build_runtime_system_prompt(&plain_config, "test-model", &[], false);
        assert!(plain_prompt.contains("runtime-session-guidance"));
        assert!(!plain_prompt.contains("coding-only-guidance"));
    }
}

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
