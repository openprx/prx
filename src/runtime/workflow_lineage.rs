//! Workflow lineage of a run: the Xin goal (workflow) and the goal step a run
//! works for.
//!
//! The ids are attribution data only. They are written on the rows a run and
//! its children produce (the `message_events.goal_id` column and the
//! `workflow_id` / `step_id` payload keys) so every tool call made on behalf
//! of a step can be listed by workflow. No code branches on them to allow or
//! refuse anything. A run outside any workflow carries none, and its rows
//! leave the column NULL and the payload keys absent, never empty.

use crate::memory::MessageEventScope;

/// Payload key of the workflow (Xin goal) id.
pub(crate) const WORKFLOW_ID_KEY: &str = "workflow_id";
/// Payload key of the workflow step id.
pub(crate) const STEP_ID_KEY: &str = "step_id";

/// The workflow and the step a run works for. Both ids are non-empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowLineage {
    pub workflow_id: String,
    pub step_id: String,
}

impl WorkflowLineage {
    /// `None` when either id is blank.
    #[must_use]
    pub fn new(workflow_id: impl Into<String>, step_id: impl Into<String>) -> Option<Self> {
        let workflow_id = workflow_id.into();
        let step_id = step_id.into();
        (!workflow_id.trim().is_empty() && !step_id.trim().is_empty()).then_some(Self { workflow_id, step_id })
    }

    /// The lineage a write scope carries: its `goal_id` (the workflow id) and
    /// its `workflow_step_id`. `None` unless both are present.
    #[must_use]
    pub fn from_scope(scope: &MessageEventScope) -> Option<Self> {
        Self::new(scope.goal_id.clone()?, scope.workflow_step_id.clone()?)
    }

    /// Write this lineage onto `scope`; `None` clears both fields.
    pub fn apply_to_scope(lineage: Option<&Self>, scope: &mut MessageEventScope) {
        scope.goal_id = lineage.map(|lineage| lineage.workflow_id.clone());
        scope.workflow_step_id = lineage.map(|lineage| lineage.step_id.clone());
    }
}

/// Add the `workflow_id` and `step_id` payload keys of `scope` to `payload`,
/// each only when the scope has it. A payload that is not an object is left
/// as it is.
pub(crate) fn insert_payload_keys(payload: &mut serde_json::Value, scope: &MessageEventScope) {
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    if let Some(workflow_id) = &scope.goal_id {
        object.insert(
            WORKFLOW_ID_KEY.to_owned(),
            serde_json::Value::from(workflow_id.as_str()),
        );
    }
    if let Some(step_id) = &scope.workflow_step_id {
        object.insert(STEP_ID_KEY.to_owned(), serde_json::Value::from(step_id.as_str()));
    }
}

/// `raw` (a JSON object payload) with the `workflow_id` and `step_id` keys of
/// `lineage` added. Without a lineage, or for a payload that is not a JSON
/// object, `raw` is returned unchanged.
pub(crate) fn payload_with_lineage(raw: String, lineage: Option<&WorkflowLineage>) -> String {
    let Some(lineage) = lineage else {
        return raw;
    };
    let Ok(serde_json::Value::Object(mut object)) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return raw;
    };
    object.insert(
        WORKFLOW_ID_KEY.to_owned(),
        serde_json::Value::from(lineage.workflow_id.as_str()),
    );
    object.insert(
        STEP_ID_KEY.to_owned(),
        serde_json::Value::from(lineage.step_id.as_str()),
    );
    serde_json::Value::Object(object).to_string()
}
