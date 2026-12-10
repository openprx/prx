//! Shared system-prompt builder facade over `crate::context::layout` and `crate::context::sources`.

use crate::context::layout::{Layout, Slot};
use crate::context::sources::{ConfiguredWorkspaceSection, CustomSection, DelegatedRoleSection, RoleIdentitySection};
use anyhow::Result;

pub use crate::context::layout::{
    CompiledSystemPrompt, PromptInputs as PromptContext, PromptSectionFingerprint, prompt_sha256,
};
pub use crate::context::sources::{
    BOOTSTRAP_MAX_CHARS, ContextHandoffSection, DateTimeSection, FULL_AUTONOMY_SAFETY, IdentitySection,
    OrchestrationSection, RuntimeSection, SafetySection, SharedChannelIdentitySection, SkillsSection, TaskSection,
    ToolEvidenceSection, WorkspaceSection, build_identity_prompt, set_share_host_identity,
};

/// Renderable prompt segment contributed to a [`SystemPromptBuilder`].
pub trait PromptSection: Sync + Send {
    /// Stable slot/section identifier recorded in compiled prompt provenance.
    fn name(&'_ self) -> &'_ str;

    /// Render the section body for `inputs`, returning an empty string when omitted.
    fn build(&'_ self, inputs: &'_ PromptContext<'_>) -> anyhow::Result<String>;
}

macro_rules! impl_prompt_section_for_sources {
    ($($source_ty:ty),+ $(,)?) => {$(
        impl PromptSection for $source_ty {
            fn name(&'_ self) -> &'_ str {
                crate::context::layout::Source::name(self)
            }

            fn build(&'_ self, inputs: &'_ PromptContext<'_>) -> anyhow::Result<String> {
                let maybe_segment = crate::context::layout::Source::render(self, inputs)?;
                Ok(maybe_segment.map_or_else(String::new, |seg| seg.text))
            }
        }
    )+};
}

impl_prompt_section_for_sources!(
    IdentitySection,
    TaskSection,
    SafetySection,
    OrchestrationSection,
    SkillsSection,
    WorkspaceSection,
    RuntimeSection,
    DateTimeSection,
    ToolEvidenceSection,
    ContextHandoffSection,
);

mod builder {
    use crate::context::layout::Layout;

    /// Ordered system-prompt assembler shared by chat, gateway, channels, and workers.
    #[derive(Default)] // canonical-prompt-builder
    pub struct CanonicalPromptBuilder {
        pub(super) layout: Layout,
    }
}

pub use self::builder::CanonicalPromptBuilder as SystemPromptBuilder;

impl builder::CanonicalPromptBuilder {
    /// Construct a builder pre-populated with the standard PRX section layout.
    #[must_use]
    pub fn r#with_defaults() -> Self {
        let layout = Layout::standard();
        Self { layout }
    }

    /// Place the tool-evidence interpretation rule into the prompt layout.
    #[must_use]
    pub fn with_tool_evidence_rule(mut self) -> Self {
        self.layout = self.layout.place(Box::new(ToolEvidenceSection));
        self
    }

    /// Ensure the context-handoff lookup rule is present in the layout.
    #[must_use]
    pub fn with_context_handoff_rule(mut self) -> Self {
        if !self.layout.has(Slot::ContextHandoff) {
            self.layout = self.layout.place(Box::new(ContextHandoffSection));
        }
        self
    }

    /// Attach delegated sub-agent role instructions after the standard sections.
    #[must_use]
    pub(crate) fn with_delegated_role(mut self, role: &'_ str) -> Self {
        self.layout = self.layout.place(Box::new(DelegatedRoleSection::new(role)));
        self
    }

    /// Override the main persona slot with a named agent's role identity text.
    #[must_use]
    pub(crate) fn with_role_identity(mut self, identity: &'_ str) -> Self {
        self.layout = self.layout.place(Box::new(RoleIdentitySection::new(identity)));
        self
    }

    /// Bind an explicit working directory and optional active `project_id` to the workspace slot.
    #[must_use]
    pub fn with_workspace_project(mut self, working_dir: std::path::PathBuf, project_id: Option<String>) -> Self {
        self.layout = self
            .layout
            .place(Box::new(ConfiguredWorkspaceSection::new(working_dir, project_id)));
        self
    }

    /// Bind an explicit working directory, active `project_id`, and runtime project trust session context.
    #[must_use]
    pub fn with_runtime_project_context(
        mut self,
        working_dir: std::path::PathBuf,
        project_id: Option<String>,
        runtime_project: Option<crate::config::project_identity::RuntimeProjectContext>,
    ) -> Self {
        self.layout = self.layout.place(Box::new(
            ConfiguredWorkspaceSection::new(working_dir, project_id).with_runtime_project(runtime_project),
        ));
        self
    }

    /// Omit `MEMORY.md` and first-run `BOOTSTRAP.md` on shared/group channel turns.
    #[must_use]
    pub fn without_memory_md(mut self) -> Self {
        self.layout = self.layout.place(Box::new(SharedChannelIdentitySection));
        self
    }

    /// Append a custom [`PromptSection`] implementation to the layout.
    #[must_use]
    pub fn add_section(self, custom: Box<dyn PromptSection>) -> Self {
        let layout = self.layout.place(Box::new(CustomSection::new(custom)));
        Self { layout }
    }

    /// Compile the prompt layout into content, character counts, and per-section SHA-256 provenance.
    pub fn compile(&'_ self, ctx: &'_ PromptContext<'_>) -> Result<CompiledSystemPrompt> {
        self.layout.compile(ctx)
    }

    /// Compile the system prompt, emit payload-free digest telemetry, and return the rendered string.
    pub fn build(&'_ self, ctx: &'_ PromptContext<'_>) -> anyhow::Result<String> {
        let compiled = self.compile(ctx)?;
        tracing::debug!(
            target: "openprx::prompt",
            prompt_sha256 = %compiled.sha256,
            prompt_chars = compiled.chars,
            sections_count = compiled.sections.len(),
            "compiled canonical system prompt"
        );
        Ok(compiled.content)
    }
}

#[cfg(test)] // prompt-builder-tests
mod tests {
    use super::*;
    use chrono::Local;
    use std::path::Path;

    const fn base_prompt_ctx<'a>(
        dir: &'a Path,
        skill_list: &'a [crate::skills::Skill],
        id_cfg: Option<&'a crate::config::IdentityConfig>,
        native: bool,
    ) -> PromptContext<'a> {
        PromptContext {
            workspace_dir: dir,
            model_name: "prx-test-model",
            skills: skill_list,
            identity_config: id_cfg,
            bootstrap_max_chars: Option::None,
            native_tools: native,
            autonomy: crate::security::AutonomyLevel::Supervised,
        }
    }

    #[core::prelude::v1::test]
    fn managed_main_identity_loads_alongside_workspace_user_profile() {
        let ws = tempfile::tempdir().expect("test: workspace tempdir");
        std::fs::write(ws.path().join("SOUL.md"), "Legacy root soul").expect("test: write legacy soul");
        crate::identity::root::initialize(ws.path(), &Default::default()).expect("test: init identity root");
        std::fs::write(ws.path().join("identities/main/SOUL.md"), "Managed main soul")
            .expect("test: write managed soul");
        std::fs::write(ws.path().join("USER.md"), "Operator profile note").expect("test: write USER.md");

        let inputs = base_prompt_ctx(ws.path(), &[], Option::None, true);
        let rendered = IdentitySection.build(&inputs).expect("test: render identity");
        assert!(rendered.contains("Managed main soul"), "test: managed soul included");
        assert!(rendered.contains("Operator profile note"), "test: USER.md included");
        assert!(!rendered.contains("Legacy root soul"), "test: legacy root soul ignored");
    }

    #[core::prelude::v1::test]
    fn aieos_inline_identity_supersedes_workspace_markdown_files() {
        let ws = tempfile::tempdir().expect("test: workspace tempdir");
        std::fs::write(ws.path().join("AGENTS.md"), "WORKSPACE_AGENTS_SENTINEL").expect("test: write AGENTS.md");

        let aieos_cfg = crate::config::IdentityConfig {
            format: String::from("aieos"),
            aieos_path: Option::None,
            aieos_inline: Some(String::from(r#"{"identity":{"names":{"first":"PRXAgent"}}}"#)),
        };
        let inputs = base_prompt_ctx(ws.path(), &[], Some(&aieos_cfg), true);
        let rendered = IdentitySection.build(&inputs).expect("test: render aieos identity");

        let has_persona = rendered.contains("PRXAgent");
        assert!(has_persona, "test: inline AIEOS name rendered");
        let leaked_md = rendered.contains("WORKSPACE_AGENTS_SENTINEL");
        assert!(!leaked_md, "test: AIEOS replaces workspace markdown identity");
    }

    #[core::prelude::v1::test]
    fn bootstrap_markdown_is_injected_only_until_completion_marker_exists() {
        let pending_ws = tempfile::tempdir().expect("test: pending tempdir");
        std::fs::write(pending_ws.path().join("BOOTSTRAP.md"), "PENDING_BOOTSTRAP_TOKEN")
            .expect("test: write BOOTSTRAP.md");
        let pending_out = IdentitySection
            .build(&base_prompt_ctx(pending_ws.path(), &[], Option::None, true))
            .expect("test: render pending bootstrap");
        assert!(
            pending_out.contains("PENDING_BOOTSTRAP_TOKEN"),
            "test: pending bootstrap injected"
        );

        let done_ws = tempfile::tempdir().expect("test: completed tempdir");
        std::fs::create_dir_all(done_ws.path().join("state")).expect("test: create state dir");
        std::fs::write(done_ws.path().join("SOUL.md"), "active-soul").expect("test: write SOUL.md");
        std::fs::write(done_ws.path().join("BOOTSTRAP.md"), "PENDING_BOOTSTRAP_TOKEN")
            .expect("test: write BOOTSTRAP.md");
        std::fs::write(done_ws.path().join("state/bootstrap.completed"), "done\n")
            .expect("test: write completion marker");
        let done_out = IdentitySection
            .build(&base_prompt_ctx(done_ws.path(), &[], Option::None, true))
            .expect("test: render completed bootstrap");
        assert!(done_out.contains("active-soul"), "test: soul retained");
        assert!(
            !done_out.contains("PENDING_BOOTSTRAP_TOKEN"),
            "test: completed bootstrap omitted"
        );
    }

    #[core::prelude::v1::test]
    fn default_builder_compiles_expected_headings_and_deterministic_provenance() {
        let ws = tempfile::tempdir().expect("test: workspace tempdir");
        let inputs = base_prompt_ctx(ws.path(), &[], Option::None, true);
        let builder = SystemPromptBuilder::with_defaults();

        let rendered = builder.build(&inputs).expect("test: build system prompt");
        for heading in [
            "## Your Task",
            "## Safety",
            "## Autonomous Orchestration",
            "## Workspace",
            "## Project Context",
        ] {
            assert!(rendered.contains(heading), "test: missing heading {heading}");
        }
        assert!(!rendered.contains("## Tools"), "test: legacy ## Tools omitted");

        let pass_one = builder.compile(&inputs).expect("test: compile pass 1");
        let pass_two = builder.compile(&inputs).expect("test: compile pass 2");
        assert_eq!(pass_one, pass_two, "test: deterministic compilation");
        assert_eq!(
            pass_one.sha256,
            prompt_sha256(&pass_one.content),
            "test: content sha256"
        );
        assert_eq!(pass_one.chars, pass_one.content.chars().count(), "test: char count");

        let slot_names: Vec<&str> = pass_one.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            slot_names,
            vec![
                "task",
                "context_handoff",
                "safety",
                "orchestration",
                "skills",
                "workspace",
                "identity",
                "datetime",
                "runtime",
            ],
            "test: canonical section order"
        );
        let skills_meta = pass_one
            .sections
            .iter()
            .find(|s| s.name == "skills")
            .expect("test: skills fingerprint entry");
        assert!(!skills_meta.included, "test: empty skills marked excluded");
        assert!(
            pass_one.sections.iter().all(|s| s.sha256.len() == 64),
            "test: 64-hex sha256 digests"
        );
    }

    #[core::prelude::v1::test]
    fn skills_section_renders_lazy_xml_catalog_with_entity_escaping() {
        let ws = tempfile::tempdir().expect("test: workspace tempdir");
        let tool_entry = crate::skills::SkillTool {
            name: String::from("verify\"gate\""),
            description: String::from("Run <gate> & report"),
            kind: String::from("shell&exec"),
            command: String::from("true"),
            args: Default::default(),
        };
        let catalog = vec![crate::skills::Skill {
            name: String::from("audit<ops>&"),
            description: String::from("Check \"quotes\" and 'apostrophes'"),
            version: String::from("0.9.0"),
            author: Option::None,
            tags: Vec::new(),
            tools: vec![tool_entry],
            prompts: vec![String::from("HIDDEN_LAZY_BODY_INSTRUCTIONS")],
            location: Option::None,
        }];
        let inputs = base_prompt_ctx(ws.path(), &catalog, Option::None, true);
        let full_prompt = SystemPromptBuilder::with_defaults()
            .build(&inputs)
            .expect("test: build prompt with skills");

        for expected_fragment in [
            "<available_skills>",
            "call `skill_read`",
            "<name>audit&lt;ops&gt;&amp;</name>",
            "<description>Check &quot;quotes&quot; and &apos;apostrophes&apos;</description>",
            "<name>verify&quot;gate&quot;</name>",
            "<description>Run &lt;gate&gt; &amp; report</description>",
            "<kind>shell&amp;exec</kind>",
        ] {
            assert!(
                full_prompt.contains(expected_fragment),
                "test: missing {expected_fragment}"
            );
        }
        assert!(
            !full_prompt.contains("HIDDEN_LAZY_BODY_INSTRUCTIONS"),
            "test: skill prompt body stays lazy until skill_read"
        );
    }

    #[core::prelude::v1::test]
    fn datetime_and_task_sections_keep_stable_prefix_and_omit_tool_call_syntax() {
        let ws = tempfile::tempdir().expect("test: workspace tempdir");
        let dt_text = DateTimeSection
            .build(&base_prompt_ctx(ws.path(), &[], Option::None, true))
            .expect("test: build datetime");
        assert!(
            dt_text.starts_with("## Current Date & Time\n\n"),
            "test: datetime heading"
        );
        assert!(dt_text.contains("Timezone: "), "test: timezone line");
        let today_iso = Local::now().format("%Y-%m-%d").to_string();
        assert!(
            !dt_text.contains(&today_iso),
            "test: volatile date omitted from static prefix"
        );

        for native_flag in [true, false] {
            let task_text = TaskSection
                .build(&base_prompt_ctx(ws.path(), &[], Option::None, native_flag))
                .expect("test: build task section");
            assert!(
                task_text.contains("Use tools when the request requires action"),
                "test: action guidance present"
            );
            assert!(
                task_text.contains("An indirect request to perform an action still requires action"),
                "test: indirect action guidance present"
            );
            for forbidden_syntax in ["<tool_call>", "<function="] {
                assert!(
                    !task_text.contains(forbidden_syntax),
                    "test: task section must not embed '{forbidden_syntax}' when native_tools={native_flag}"
                );
            }
        }
    }
}
