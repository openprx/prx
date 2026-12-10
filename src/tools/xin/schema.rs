//! The `xin` tool's execution schema: the private conditional contract and,
//! through `publish_flat_schema`, the flat schema published to the model.

use super::XinTool;
use serde_json::json;

impl XinTool {
    pub(super) fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new(move_id_min_length_to_action_clauses(
                crate::tools::schema::with_action_alternatives(
                    crate::tools::schema::with_action_alternatives(
                        crate::tools::schema::with_action_requirements(
                            json!({
                                "type": "object",
                                "properties": {
                                    "action": {
                                        "type": "string",
                                        "enum": [
                                            "list", "get", "events", "runs", "add", "update", "remove", "pause", "resume", "cancel", "run", "status",
                                            "goal_list", "goal_get", "goal_add", "goal_pause", "goal_resume", "goal_cancel", "goal_remove",
                                            "goal_run", "step_list", "step_get", "step_add", "step_retry", "step_skip", "step_remove"
                                        ],
                                        "description": "Task actions: create with 'add'; inspect with \
                                                        'list'/'get'/'runs'/'events'/'status'; change with 'update'; \
                                                        control with 'pause'/'resume'/'cancel'/'run'; delete with 'remove'. \
                                                        Goal-workflow actions (a goal is a dependency graph of steps): \
                                                        'goal_add' creates the goal with all its 'steps' in one call; \
                                                        'goal_list', 'goal_get'; 'goal_pause', 'goal_resume', \
                                                        'goal_cancel', 'goal_remove'; 'goal_run' clears the retry wait \
                                                        of every pending step. Step actions within a goal: 'step_add', \
                                                        'step_list', 'step_get'; 'step_retry' resets a step and every \
                                                        step depending on it; 'step_skip' marks a step satisfied for its \
                                                        dependents; 'step_remove' deletes it. 'runs' with 'goal_id' or \
                                                        'step_id' lists the step attempts."
                                    },
                                    "task_id": {
                                        "type": "string",
                                        "description": "Task ID for 'get'/'runs'/'update'/'run'/'pause'/'resume'/'cancel'/'remove'; the Goal ID when 'events' is called on a goal. 'runs' takes it, 'goal_id' or 'step_id'."
                                    },
                                    "goal_id": {
                                        "type": "string",
                                        "description": "Goal ID for 'goal_get'/'goal_pause'/'goal_resume'/'goal_cancel'/'goal_remove'/'goal_run'/'step_list'/'step_add'; with 'runs', every step attempt of the goal."
                                    },
                                    "step_id": {
                                        "type": "string",
                                        "description": "Step ID for 'step_get'/'step_retry'/'step_skip'/'step_remove'; with 'runs', the attempts of this step."
                                    },
                                    "name": {
                                        "type": "string",
                                        "description": "Name: the task for 'add', the goal for 'goal_add', the step for 'step_add'; also one of the fields 'update' may change."
                                    },
                                    "description": {
                                        "type": "string",
                                        "description": "Free-text description for 'add' and 'step_add'; also one of the fields 'update' may change."
                                    },
                                    "payload": {
                                        "type": "string",
                                        "description": "Work to run — prompt for agent_session, command for shell. Required by 'add' and 'step_add'; also one of the fields 'update' may change."
                                    },
                                    "execution_mode": {
                                        "type": "string",
                                        "enum": ["agent_session", "shell"],
                                        "description": "agent_session (LLM, default) or shell (command)."
                                    },
                                    "priority": {
                                        "type": "string",
                                        "enum": ["low", "normal", "high", "critical"],
                                        "description": "Priority (default normal); also one of the fields 'update' may change."
                                    },
                                    "recurring": {
                                        "type": "boolean",
                                        "description": "Repeat the task (default false)."
                                    },
                                    "interval_secs": {
                                        "type": "integer",
                                        "description": "Repeat interval in seconds, at least 1 (recurring only); also one of the fields 'update' may change."
                                    },
                                    "context": {
                                        "type": "string",
                                        "enum": ["task", "fresh"],
                                        "description": "'task' (default) replays the earlier runs of this task's session; 'fresh' starts every run without them. Accepted by 'add' and 'update'; goal steps always use their goal's shared session."
                                    },
                                    "deliver": {
                                        "type": "string",
                                        "enum": ["note", "message", "none"],
                                        "description": "How the owner hears about a finished run (a goal: once, when it completes or fails): note at the next turn (default), message into the creating session, or none. A one-off agent task or a goal created from a session defaults to message. Accepted by 'add', 'update' and 'goal_add'."
                                    },
                                    "limit": {
                                        "type": "integer",
                                        "description": "Max run-history entries (1-50, default 20)."
                                    },
                                    "lease_ttl_secs": {
                                        "type": "integer",
                                        "description": "Per-step lease TTL; 0 uses the execution-mode default."
                                    },
                                    "key": {
                                        "type": "string",
                                        "description": "Step key for 'step_add', unique in the goal: lowercase letters, digits, '_' and '-', starting with a letter or digit, at most 64 characters. Omitted: s{position}."
                                    },
                                    "depends_on": {
                                        "type": "array",
                                        "items": {"type": "string"},
                                        "description": "Keys of the steps a 'step_add' step waits for. Omitted: the step created just before it; [] runs it without waiting."
                                    },
                                    "max_attempts": {
                                        "type": "integer",
                                        "minimum": 1,
                                        "description": "Attempts after which a failing 'step_add' step stays failed. Omitted: retried without a ceiling, with a growing wait."
                                    },
                                    "retry_backoff_secs": {
                                        "type": "integer",
                                        "minimum": 0,
                                        "description": "First retry wait in seconds of a 'step_add' step, doubling per attempt; 0 retries at once. Omitted: the configured default."
                                    },
                                    "provider": {
                                        "type": "string",
                                        "description": "Provider an agent_session 'step_add' step runs on. Omitted: the goal's default (the creating turn's provider)."
                                    },
                                    "model": {
                                        "type": "string",
                                        "description": "Model an agent_session 'step_add' step runs on. Omitted: the goal's default (the creating turn's model)."
                                    },
                                    "steps": {
                                        "type": "array",
                                        "description": "The steps 'goal_add' creates with the goal, in one call. Each item takes the step fields of 'step_add': 'key', 'depends_on' (keys of this call or omitted for the previous item; [] for none), 'max_attempts', 'retry_backoff_secs', 'provider', 'model'. Steps whose dependencies are done run in parallel.",
                                        "items": step_item_schema()
                                    }
                                },
                                "required": ["action"]
                            }),
                            "action",
                            &[
                                crate::tools::schema::ActionRequirement {
                                    action: "get",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "events",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "add",
                                    required: &["name", "payload"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "update",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "remove",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "pause",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "resume",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "cancel",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "run",
                                    required: &["task_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_get",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_add",
                                    required: &["name"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_pause",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_resume",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_cancel",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_remove",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_list",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_get",
                                    required: &["step_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_add",
                                    required: &["goal_id", "name", "payload"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_retry",
                                    required: &["step_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "goal_run",
                                    required: &["goal_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_skip",
                                    required: &["step_id"],
                                },
                                crate::tools::schema::ActionRequirement {
                                    action: "step_remove",
                                    required: &["step_id"],
                                },
                            ],
                        ),
                        "action",
                        "update",
                        &[
                            &["task_id", "name"],
                            &["task_id", "description"],
                            &["task_id", "priority"],
                            &["task_id", "payload"],
                            &["task_id", "interval_secs"],
                            &["task_id", "context"],
                            &["task_id", "deliver"],
                        ],
                    ),
                    "action",
                    "runs",
                    &[&["task_id"], &["goal_id"], &["step_id"]],
                ),
            ))
        });
        &SCHEMA
    }
}

const OPTIONAL_SIBLING_IDS: &[&str] = &["task_id", "goal_id", "step_id"];

/// Keep root `task_id`, `goal_id`, and `step_id` free of unconditional
/// `minLength: 1` so flat-schema callers may pass empty strings for unused
/// sibling IDs, while enforcing `minLength: 1` on whichever target ID an
/// action actually requires.
fn move_id_min_length_to_action_clauses(mut schema: serde_json::Value) -> serde_json::Value {
    let Some(root) = schema.as_object_mut() else {
        return schema;
    };
    if let Some(properties) = root.get_mut("properties").and_then(serde_json::Value::as_object_mut) {
        for id in OPTIONAL_SIBLING_IDS {
            if let Some(property) = properties.get_mut(*id).and_then(serde_json::Value::as_object_mut) {
                property.remove("minLength");
            }
        }
    }
    if let Some(clauses) = root.get_mut("allOf").and_then(serde_json::Value::as_array_mut) {
        for clause in clauses {
            let Some(then) = clause
                .as_object_mut()
                .and_then(|entry| entry.get_mut("then"))
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            attach_id_min_length(then, false);
            if let Some(branches) = then.get_mut("anyOf").and_then(serde_json::Value::as_array_mut) {
                for branch in branches {
                    if let Some(branch_obj) = branch.as_object_mut() {
                        attach_id_min_length(branch_obj, true);
                    }
                }
            }
        }
    }
    schema
}

fn attach_id_min_length(target: &mut serde_json::Map<String, serde_json::Value>, in_any_of: bool) {
    let Some(required) = target.get("required").and_then(serde_json::Value::as_array) else {
        return;
    };
    let required_names: Vec<&str> = required.iter().filter_map(serde_json::Value::as_str).collect();
    if required_names.is_empty() {
        return;
    }
    let id_props: serde_json::Map<String, serde_json::Value> = required_names
        .iter()
        .copied()
        .filter(|name| OPTIONAL_SIBLING_IDS.contains(name))
        .map(|name| (name.to_string(), json!({ "minLength": 1 })))
        .collect();
    if id_props.is_empty() {
        return;
    }
    if id_props.len() == required_names.len() {
        target.insert("properties".to_string(), serde_json::Value::Object(id_props));
    } else if !in_any_of {
        target.insert(
            "allOf".to_string(),
            json!([{ "properties": serde_json::Value::Object(id_props) }]),
        );
    }
}

/// One item of `goal_add`'s `steps`: the step fields of `step_add`.
fn step_item_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "key": {"type": "string"},
            "name": {"type": "string"},
            "description": {"type": "string"},
            "payload": {"type": "string"},
            "execution_mode": {"type": "string", "enum": ["agent_session", "shell"]},
            "lease_ttl_secs": {"type": "integer"},
            "depends_on": {"type": "array", "items": {"type": "string"}},
            "max_attempts": {"type": "integer", "minimum": 1},
            "retry_backoff_secs": {"type": "integer", "minimum": 0},
            "provider": {"type": "string"},
            "model": {"type": "string"}
        },
        "required": ["name", "payload"]
    })
}
