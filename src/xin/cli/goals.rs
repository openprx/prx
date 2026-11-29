//! `prx xin goals` handlers.

use super::step_input::parse_steps;
use super::views::{goal_header, goal_with_steps, goals_table, print_json, runs_table, step_views, steps_table};
use crate::XinGoalCommands;
use crate::config::Config;
use crate::cron::ScheduledDeliver;
use crate::xin::store;
use crate::xin::types::{JobOrigin, NewXinGoal, TaskKind, TaskPriority, XinGoal};
use anyhow::{Context, Result};
use serde_json::json;

pub(super) fn handle_goal_command(command: XinGoalCommands, config: &Config) -> Result<()> {
    match command {
        XinGoalCommands::List { json } => {
            let goals = store::list_goals(config)?;
            if json {
                print_json(&serde_json::to_value(&goals)?)?;
            } else if goals.is_empty() {
                println!("No xin goals.");
            } else {
                println!("{}", goals_table(&goals));
            }
        }
        XinGoalCommands::Get { id, json } => {
            let goal = store::get_goal(config, &id)?;
            show_goal(config, &goal, json)?;
        }
        XinGoalCommands::Steps { id, json } => {
            store::get_goal(config, &id)?;
            let steps = store::list_steps(config, &id)?;
            if json {
                print_json(&json!({ "steps": step_views(&steps) }))?;
            } else {
                println!("{}", steps_table(&steps));
            }
        }
        XinGoalCommands::Runs { id, json } => {
            store::get_goal(config, &id)?;
            let runs = store::list_goal_step_runs(config, &id)?;
            if json {
                print_json(&json!({ "runs": runs }))?;
            } else {
                println!("{}", runs_table(&runs));
            }
        }
        XinGoalCommands::Add {
            name,
            description,
            priority,
            deliver,
            steps,
            steps_file,
            json,
        } => {
            let raw = match (steps, steps_file) {
                (Some(raw), _) => Some(raw),
                (None, Some(path)) => {
                    Some(std::fs::read_to_string(&path).with_context(|| format!("cannot read --steps-file '{path}'"))?)
                }
                (None, None) => None,
            };
            let initial_steps = raw.as_deref().map(parse_steps).transpose()?.unwrap_or_default();
            let goal = store::add_goal_with_creator_stamp(
                config,
                &NewXinGoal {
                    owner_id: None,
                    topic_id: None,
                    parent_task_id: None,
                    source_message_event_id: None,
                    origin_link: crate::xin::types::XinWorkLink::default(),
                    name,
                    description,
                    kind: TaskKind::User,
                    priority: TaskPriority::from_str_lossy(&priority),
                    deliver: ScheduledDeliver::parse(&deliver),
                    default_provider: None,
                    default_model: None,
                    initial_steps,
                },
                &JobOrigin::LocalOperator,
                // The operator's own command (V9).
                crate::cron::JobCreator::OperatorCli,
                &crate::security::agent_level::CreatorStamp::default(),
            )?;
            if json {
                print_json(&goal_with_steps(config, &goal)?)?;
            } else {
                println!("Created xin goal {} ({})", goal.id, goal.name);
                if goal.steps_total > 0 {
                    println!("{}", steps_table(&store::list_steps(config, &goal.id)?));
                }
            }
        }
        XinGoalCommands::Run { id, json } => {
            let cleared = store::clear_goal_backoff(config, &id)?;
            let goal = store::get_goal(config, &id)?;
            if json {
                let mut view = goal_with_steps(config, &goal)?;
                if let Some(object) = view.as_object_mut() {
                    object.insert("cleared".to_string(), json!(cleared));
                }
                print_json(&view)?;
            } else {
                println!("Cleared the retry wait of {cleared} step(s) of xin goal {id}");
            }
        }
        XinGoalCommands::Pause { id } => {
            store::pause_goal(config, &id)?;
            println!("Paused xin goal {id}");
        }
        XinGoalCommands::Resume { id } => {
            store::resume_goal(config, &id)?;
            println!("Resumed xin goal {id}");
        }
        XinGoalCommands::Cancel { id } => {
            store::cancel_goal(config, &id)?;
            println!("Cancelled xin goal {id}");
        }
        XinGoalCommands::Remove { id } => {
            store::remove_goal(config, &id)?;
            println!("Removed xin goal {id}");
        }
    }
    Ok(())
}

fn show_goal(config: &Config, goal: &XinGoal, json: bool) -> Result<()> {
    if json {
        print_json(&goal_with_steps(config, goal)?)
    } else {
        println!("{}", goal_header(goal));
        println!("{}", steps_table(&store::list_steps(config, &goal.id)?));
        Ok(())
    }
}
