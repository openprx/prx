//! One step as the operator gives it: the flags of `prx xin steps add` or an
//! item of `prx xin goals add --steps`. The fields are the `xin` tool's step
//! fields; the store validates keys, dependencies and cycles.

use super::cli_shell_grant;
use crate::xin::types::{ExecutionMode, NewXinStep};
use anyhow::{Result, bail};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StepInput {
    pub(super) name: String,
    pub(super) payload: String,
    pub(super) key: Option<String>,
    /// Absent: depend on the step created just before; `[]`: no dependency.
    pub(super) depends_on: Option<Vec<String>>,
    pub(super) description: Option<String>,
    pub(super) execution_mode: Option<String>,
    pub(super) max_attempts: Option<u32>,
    pub(super) retry_backoff_secs: Option<u64>,
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) lease_ttl_secs: u64,
}

fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl StepInput {
    pub(super) fn into_new_step(self) -> Result<NewXinStep> {
        let name = non_blank(Some(self.name)).ok_or_else(|| anyhow::anyhow!("Missing step 'name'"))?;
        let payload = non_blank(Some(self.payload)).ok_or_else(|| anyhow::anyhow!("Missing step 'payload'"))?;
        let execution_mode = match self.execution_mode.as_deref().unwrap_or("agent_session") {
            "agent_session" => ExecutionMode::AgentSession,
            "shell" => ExecutionMode::Shell,
            other => bail!("Unsupported user step execution_mode '{other}'"),
        };
        if self.max_attempts == Some(0) {
            bail!("Step 'max_attempts' must be an integer from 1 to {}", u32::MAX);
        }
        Ok(NewXinStep {
            key: self.key,
            depends_on: self.depends_on,
            name,
            description: self.description,
            approval_grant_json: cli_shell_grant(&execution_mode, &payload)?,
            execution_mode,
            payload,
            max_attempts: self.max_attempts,
            retry_backoff_secs: self.retry_backoff_secs,
            provider: non_blank(self.provider),
            model: non_blank(self.model),
            lease_ttl_secs: self.lease_ttl_secs,
        })
    }
}

/// Parse the `--steps` array: every item is checked, and an error names the
/// item. Dependencies and keys are validated by the store at creation.
pub(super) fn parse_steps(raw: &str) -> Result<Vec<NewXinStep>> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| anyhow::anyhow!("'steps' is not valid JSON: {error}"))?;
    let serde_json::Value::Array(items) = value else {
        bail!("'steps' must be an array of step objects");
    };
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            serde_json::from_value::<StepInput>(item)
                .map_err(anyhow::Error::from)
                .and_then(StepInput::into_new_step)
                .map_err(|error| anyhow::anyhow!("steps[{index}]: {error}"))
        })
        .collect()
}
