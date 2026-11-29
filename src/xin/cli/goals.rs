//! `prx xin goals` handlers.

use crate::XinGoalCommands;
use crate::config::Config;
use crate::xin::store;
use crate::xin::types::{JobOrigin, NewXinGoal, TaskKind, TaskPriority};
use anyhow::Result;

pub(super) fn handle_goal_command(command: XinGoalCommands, config: &Config) -> Result<()> {
    match command {
        XinGoalCommands::List => {
            println!("{}", serde_json::to_string_pretty(&store::list_goals(config)?)?);
        }
        XinGoalCommands::Get { id } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "goal": store::get_goal(config, &id)?,
                    "steps": store::list_steps(config, &id)?,
                }))?
            );
        }
        XinGoalCommands::Add {
            name,
            description,
            priority,
        } => {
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
                    deliver: crate::cron::ScheduledDeliver::default(),
                    default_provider: None,
                    default_model: None,
                    initial_steps: Vec::new(),
                },
                &JobOrigin::LocalOperator,
                // The operator's own command (V9).
                crate::cron::JobCreator::OperatorCli,
                &crate::security::agent_level::CreatorStamp::default(),
            )?;
            println!("Created xin goal {} ({})", goal.id, goal.name);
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
