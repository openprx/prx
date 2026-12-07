//! agents_list — list configured delegate agents.
//!
//! Returns the names and configurations of agents defined in the
//! `[agents]` section of the config. These are the agents that can be
//! targeted by `sessions_spawn` (task delegation).
//!
//! Aligns with OpenClaw's `agents_list` tool.

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::config::DelegateAgentConfig;
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

/// Tool that lists all configured delegate agents.
pub struct AgentsListTool {
    agents: Arc<HashMap<String, DelegateAgentConfig>>,
}

impl AgentsListTool {
    pub fn new(agents: HashMap<String, DelegateAgentConfig>) -> Self {
        Self {
            agents: Arc::new(agents),
        }
    }
}

#[async_trait]
impl Tool for AgentsListTool {
    fn name(&self) -> &str {
        "agents_list"
    }

    fn description(&self) -> &str {
        "List the agent IDs you can target with sessions_spawn for delegating tasks. \
         Shows each agent's name, provider, model, and capabilities."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {},
            "required": []
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if self.agents.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: "No delegate agents configured. \
                         Add agents under [agents.*] in your config to enable delegation."
                    .into(),
                error: None,
            });
        }

        let mut lines: Vec<String> = self
            .agents
            .iter()
            .map(|(name, cfg)| {
                let agentic_tag = if cfg.agentic { " [agentic]" } else { "" };
                let disabled_tag = if cfg.enabled { "" } else { " [disabled]" };
                let status = if cfg.enabled { "enabled" } else { "disabled" };
                let identity_dir = cfg.identity_dir.as_deref().unwrap_or("(workspace root)");
                let spawn_enabled = cfg.enabled && cfg.spawn_enabled.unwrap_or(true);
                let model_line = if cfg.model.trim().is_empty() {
                    String::new()
                } else {
                    format!("\n  Model: {}", cfg.model)
                };
                format!(
                    "• **{name}**{agentic_tag}{disabled_tag}\n  Status: {status}\n  Identity dir: {identity_dir}\n  Spawn enabled: {spawn_enabled}{model_line}\n  Provider: {}\n  Max depth: {}",
                    crate::providers::redact_endpoint_userinfo(&cfg.provider),
                    cfg.max_depth
                )
            })
            .collect();

        // Sort for deterministic output
        lines.sort();

        Ok(ToolResult {
            success: true,
            output: format!(
                "Configured agents ({} total):\n\n{}",
                self.agents.len(),
                lines.join("\n\n")
            ),
            error: None,
        })
    }
    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DelegateAgentConfig;

    fn make_agent(provider: &str, model: &str) -> DelegateAgentConfig {
        DelegateAgentConfig {
            rf_account_id: None,
            messaging: crate::config::schema::AgentMessaging::default(),
            approval_wait_secs: 600,
            limits: crate::config::AgentLimits::default(),
            provider: provider.to_string(),
            model: model.to_string(),
            system_prompt: None,
            api_key: None,
            credential_ref: None,
            temperature: None,
            max_depth: 3,
            agentic: false,
            allowed_tools: Vec::new(),
            identity_dir: None,
            memory_scope: None,
            spawn_enabled: None,
            enabled: true,
            autonomy: None,
            parent: None,
            profile: None,
            skills: None,
            tool_approvals: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn name_and_description() {
        let tool = AgentsListTool::new(HashMap::new());
        assert_eq!(tool.name(), "agents_list");
        assert!(!tool.description().is_empty(), "expected a non-empty value");
    }

    #[tokio::test]
    async fn no_agents_returns_helpful_message() {
        let tool = AgentsListTool::new(HashMap::new());
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No delegate agents"));
    }

    #[tokio::test]
    async fn lists_agents() {
        let mut agents = HashMap::new();
        agents.insert("researcher".to_string(), make_agent("anthropic", "claude-3-5-sonnet"));
        agents.insert("coder".to_string(), make_agent("openai", "gpt-4o"));
        let tool = AgentsListTool::new(agents);

        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("researcher"));
        assert!(result.output.contains("coder"));
        assert!(result.output.contains("2 total"));
    }

    #[tokio::test]
    async fn agentic_flag_shown() {
        let mut agents = HashMap::new();
        agents.insert(
            "super-agent".to_string(),
            DelegateAgentConfig {
                messaging: crate::config::schema::AgentMessaging::default(),
                approval_wait_secs: 600,
                agentic: true,
                ..make_agent("openai", "gpt-4o")
            },
        );
        let tool = AgentsListTool::new(agents);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.output.contains("[agentic]"));
    }

    #[tokio::test]
    async fn output_includes_identity_and_spawn_fields() {
        let mut agents = HashMap::new();
        let mut cfg = make_agent("openai", "gpt-4o");
        cfg.identity_dir = Some("identities/alpha".into());
        cfg.spawn_enabled = Some(false);
        agents.insert("alpha".to_string(), cfg);

        let tool = AgentsListTool::new(agents);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("Identity dir: identities/alpha"));
        assert!(result.output.contains("Spawn enabled: false"));
        assert!(result.output.contains("Model: gpt-4o"));
    }

    #[tokio::test]
    async fn disabled_agent_is_clearly_labeled() {
        let mut agents = HashMap::new();
        agents.insert("active".to_string(), make_agent("openai", "gpt-4o"));
        let mut retired = make_agent("anthropic", "claude-3-5-sonnet");
        retired.enabled = false;
        retired.spawn_enabled = Some(true);
        agents.insert("retired".to_string(), retired);

        let tool = AgentsListTool::new(agents);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(
            result.output.contains("**active**\n  Status: enabled"),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("**retired** [disabled]\n  Status: disabled"),
            "{}",
            result.output
        );
        let retired_block = result.output.split("**retired**").nth(1).expect("retired agent entry");
        assert!(
            retired_block.contains("Spawn enabled: false"),
            "disabled agent must report Spawn enabled: false: {retired_block}"
        );
    }
}
