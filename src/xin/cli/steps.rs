//! `prx xin steps` handlers.

use super::{cli_shell_grant, execution_mode};
use crate::XinStepCommands;
use crate::config::Config;
use crate::xin::store;
use crate::xin::types::NewXinStep;
use anyhow::Result;

pub(super) fn handle_step_command(command: XinStepCommands, config: &Config) -> Result<()> {
    match command {
        XinStepCommands::List { goal_id } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&store::list_steps(config, &goal_id)?)?
            );
        }
        XinStepCommands::Get { id } => {
            println!("{}", serde_json::to_string_pretty(&store::get_step(config, &id)?)?);
        }
        XinStepCommands::Add {
            goal_id,
            name,
            payload,
            description,
            execution_mode: mode,
            lease_ttl_secs,
        } => {
            let mode = execution_mode(&mode);
            let step = store::add_step(
                config,
                &goal_id,
                &NewXinStep {
                    // No key and no `depends_on`: the step depends on the
                    // goal's previous step.
                    key: None,
                    depends_on: None,
                    name,
                    description,
                    execution_mode: mode.clone(),
                    approval_grant_json: cli_shell_grant(&mode, &payload)?,
                    payload,
                    max_attempts: None,
                    retry_backoff_secs: None,
                    provider: None,
                    model: None,
                    lease_ttl_secs,
                },
            )?;
            println!(
                "Created xin step {} (goal {}, key {}, position {})",
                step.id, step.goal_id, step.key, step.position
            );
        }
        XinStepCommands::Retry { id } => {
            let retry = store::retry_step(config, &id)?;
            println!("Retry queued for xin step {}", retry.step.id);
        }
    }
    Ok(())
}
