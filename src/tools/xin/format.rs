//! Text renderings of Xin tasks, runs, events, goals and steps for the tool's output.

use crate::xin::types::{XinGoal, XinRun, XinStep, XinTask, XinTaskEvent};

pub(super) fn format_task_line(task: &XinTask) -> String {
    let enabled_marker = if task.enabled { "●" } else { "○" };
    format!(
        "{enabled_marker} {} | {} | {} | prio={} | mode={} | runs={} fails={}",
        task.id,
        task.name,
        task.status.as_str(),
        task.priority.as_i32(),
        task.execution_mode.as_str(),
        task.run_count,
        task.fail_count,
    )
}

pub(super) fn format_task_detail(task: &XinTask) -> String {
    let mut lines = Vec::new();
    lines.push(format!("ID:          {}", task.id));
    if let Some(owner_id) = &task.owner_id {
        lines.push(format!("Owner:       {owner_id}"));
    }
    if let Some(topic_id) = &task.topic_id {
        lines.push(format!("Topic:       {topic_id}"));
    }
    if let Some(parent_task_id) = &task.parent_task_id {
        lines.push(format!("Parent Task: {parent_task_id}"));
    }
    if let Some(source_event_id) = &task.source_message_event_id {
        lines.push(format!("Source Msg:  {source_event_id}"));
    }
    lines.push(format!("Name:        {}", task.name));
    if let Some(ref desc) = task.description {
        lines.push(format!("Description: {desc}"));
    }
    lines.push(format!("Kind:        {}", task.kind.as_str()));
    lines.push(format!("Status:      {}", task.status.as_str()));
    lines.push(format!("Priority:    {}", task.priority.as_i32()));
    lines.push(format!("Mode:        {}", task.execution_mode.as_str()));
    lines.push(format!("Payload:     {}", task.payload));
    lines.push(format!("Recurring:   {}", task.recurring));
    if task.recurring {
        lines.push(format!("Interval:    {}s", task.interval_secs));
    }
    lines.push(format!("Context:     {}", task.context.as_str()));
    lines.push(format!("Deliver:     {}", task.deliver.as_str()));
    lines.push(format!("Enabled:     {}", task.enabled));
    lines.push(format!("Runs:        {}", task.run_count));
    lines.push(format!("Failures:    {}", task.fail_count));
    lines.push("Failure Cap: none (legacy value ignored)".to_string());
    lines.push(format!("Next Run:    {}", task.next_run_at.to_rfc3339()));
    if let Some(last) = &task.last_run_at {
        lines.push(format!("Last Run:    {}", last.to_rfc3339()));
    }
    if let Some(status) = &task.last_status {
        lines.push(format!("Last Status: {status}"));
    }
    if let Some(output) = &task.last_output {
        let truncated = if output.len() > 500 {
            // Find a valid UTF-8 char boundary at or before 500 bytes
            let mut cutoff = 500;
            while cutoff > 0 && !output.is_char_boundary(cutoff) {
                cutoff -= 1;
            }
            let mut s = output[..cutoff].to_string();
            s.push_str("...");
            s
        } else {
            output.clone()
        };
        lines.push(format!("Last Output: {truncated}"));
    }
    lines.join("\n")
}

pub(super) fn format_task_event(event: &XinTaskEvent) -> String {
    let mut parts = vec![
        event.created_at.to_rfc3339(),
        event.event_type.clone(),
        format!("status={}", event.status.as_deref().unwrap_or("-")),
    ];
    if let Some(owner_id) = &event.owner_id {
        parts.push(format!("owner={owner_id}"));
    }
    if let Some(topic_id) = &event.topic_id {
        parts.push(format!("topic={topic_id}"));
    }
    if let Some(parent_task_id) = &event.parent_task_id {
        parts.push(format!("parent={parent_task_id}"));
    }
    parts.join(" | ")
}

pub(super) fn format_run(run: &XinRun) -> String {
    let output = run.output.as_deref().unwrap_or("-");
    let output = if output.chars().count() > 500 {
        format!("{}...", output.chars().take(500).collect::<String>())
    } else {
        output.to_string()
    };
    format!(
        "{} | {} | {}ms | {}",
        run.started_at.to_rfc3339(),
        run.status,
        run.duration_ms,
        output
    )
}

pub(super) fn format_goal(goal: &XinGoal) -> String {
    format!(
        "{} | {} | {} | steps={}/{} | enabled={}",
        goal.id,
        goal.name,
        goal.status.as_str(),
        goal.steps_completed,
        goal.steps_total,
        goal.enabled
    )
}

pub(super) fn format_step(step: &XinStep) -> String {
    format!(
        "{} | key={} | position={} | {} | {} | mode={} | attempts={}",
        step.id,
        step.key,
        step.position,
        step.name,
        step.status.as_str(),
        step.execution_mode.as_str(),
        step.attempts
    )
}
