//! `prx xin steps` handlers.

use super::step_input::StepInput;
use super::views::{print_json, runs_table, step_in_goal, step_views, steps_table};
use crate::XinStepCommands;
use crate::config::Config;
use crate::xin::store;
use anyhow::Result;
use serde_json::json;

pub(super) fn handle_step_command(command: XinStepCommands, config: &Config) -> Result<()> {
    match command {
        XinStepCommands::List { goal_id, json } => {
            let steps = store::list_steps(config, &goal_id)?;
            if json {
                print_json(&json!({ "steps": step_views(&steps) }))?;
            } else {
                println!("{}", steps_table(&steps));
            }
        }
        XinStepCommands::Get { id, json } => {
            let step = store::get_step(config, &id)?;
            if json {
                print_json(&step_in_goal(config, &step)?)?;
            } else {
                print_json(&serde_json::to_value(&step)?)?;
            }
        }
        XinStepCommands::Add {
            goal_id,
            name,
            payload,
            description,
            execution_mode,
            lease_ttl_secs,
            key,
            depends_on,
            no_depends,
            max_attempts,
            retry_backoff_secs,
            provider,
            model,
            json,
        } => {
            // Neither flag: the step depends on the goal's previous step.
            // `--no-depends` is an explicit empty list: it runs in parallel.
            let depends_on = if no_depends {
                Some(Vec::new())
            } else if depends_on.is_empty() {
                None
            } else {
                Some(depends_on)
            };
            let step = store::add_step(
                config,
                &goal_id,
                &StepInput {
                    name,
                    payload,
                    key,
                    depends_on,
                    description,
                    execution_mode: Some(execution_mode),
                    max_attempts,
                    retry_backoff_secs,
                    provider,
                    model,
                    lease_ttl_secs,
                }
                .into_new_step()?,
            )?;
            if json {
                print_json(&step_in_goal(config, &step)?)?;
            } else {
                println!(
                    "Created xin step {} (goal {}, key {}, position {})",
                    step.id, step.goal_id, step.key, step.position
                );
            }
        }
        XinStepCommands::Retry { id, json } => {
            let retry = store::retry_step(config, &id)?;
            if json {
                let mut view = step_in_goal(config, &retry.step)?;
                if let Some(object) = view.as_object_mut() {
                    object.insert("reset".to_string(), json!(retry.reset));
                }
                print_json(&view)?;
            } else {
                println!(
                    "Retry queued for xin step {} ({} step(s) reset)",
                    retry.step.id,
                    retry.reset.len()
                );
            }
        }
        XinStepCommands::Skip { id, json } => {
            let step = store::skip_step(config, &id)?;
            if json {
                print_json(&step_in_goal(config, &step)?)?;
            } else {
                println!("Skipped xin step {}", step.id);
            }
        }
        XinStepCommands::Remove { id, json } => {
            store::remove_step(config, &id)?;
            if json {
                print_json(&json!({ "id": id, "removed": true }))?;
            } else {
                println!("Removed xin step {id}");
            }
        }
        XinStepCommands::Runs { id, json } => {
            store::get_step(config, &id)?;
            let runs = store::list_step_runs(config, &id)?;
            if json {
                print_json(&json!({ "runs": runs }))?;
            } else {
                println!("{}", runs_table(&runs));
            }
        }
    }
    Ok(())
}
