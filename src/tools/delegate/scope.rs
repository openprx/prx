//! The caller scope of one delegate run and the event scope it records under.
use crate::memory::MessageEventScope;
use crate::runtime::envelope::RuntimeEnvelope;

#[derive(Debug, Clone)]
pub(super) struct DelegateScope {
    pub(super) sender: String,
    pub(super) channel: String,
    pub(super) chat_id: String,
    pub(super) owner_id: Option<String>,
    pub(super) topic_id: Option<String>,
    pub(super) task_id: Option<String>,
    pub(super) source_message_event_id: Option<String>,
    pub(super) config_generation_id: Option<u64>,
    pub(super) config_source_revision: Option<String>,
    pub(super) parent_run_id: Option<String>,
    pub(super) parent_session_key: Option<String>,
    pub(super) parent_operation_id: Option<String>,
}

impl DelegateScope {
    pub(super) fn from_execution_context(context: &crate::tools::ToolExecutionContext) -> Self {
        Self {
            sender: context.sender().to_owned(),
            channel: context.channel().to_owned(),
            chat_id: context.chat_id.clone(),
            owner_id: context.envelope.owner_id.clone(),
            topic_id: context.envelope.topic_id.clone(),
            task_id: context.envelope.task_id.clone(),
            source_message_event_id: context.envelope.source_message_event_id.clone(),
            config_generation_id: context.envelope.config_generation_id,
            config_source_revision: context.envelope.config_source_revision.clone(),
            parent_run_id: context.envelope.run_id.clone().filter(|v| !v.trim().is_empty()),
            parent_session_key: (!context.envelope.session_key.trim().is_empty())
                .then(|| context.envelope.session_key.clone()),
            parent_operation_id: crate::memory::write_provenance::installed()
                .and_then(|p| p.operation_id().map(str::to_owned))
                .filter(|v| !v.trim().is_empty()),
        }
    }
}

pub(super) fn parse_delegate_scope(args: &serde_json::Value) -> Option<DelegateScope> {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !trusted {
        return None;
    }

    let scope = args.get("_prx_scope").and_then(serde_json::Value::as_object)?;
    let sender = scope
        .get("sender")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    let channel = scope
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    let _chat_type = scope
        .get("chat_type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    let chat_id = scope
        .get("chat_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();

    Some(DelegateScope {
        sender,
        channel,
        chat_id,
        owner_id: scope
            .get("owner_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        topic_id: scope
            .get("topic_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        task_id: scope
            .get("task_id")
            .or_else(|| scope.get("parent_task_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        source_message_event_id: scope
            .get("message_event_id")
            .or_else(|| scope.get("source_message_event_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        config_generation_id: scope.get("config_generation_id").and_then(serde_json::Value::as_u64),
        config_source_revision: scope
            .get("config_source_revision")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        parent_run_id: scope
            .get("parent_run_id")
            .or_else(|| scope.get("run_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        parent_session_key: scope
            .get("parent_session_key")
            .or_else(|| scope.get("session_key"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        parent_operation_id: scope
            .get("parent_operation_id")
            .or_else(|| scope.get("operation_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    })
}

pub(super) fn delegate_session_key(scope: Option<&DelegateScope>) -> String {
    scope
        .map(|scope| format!("delegate:{}:{}:{}", scope.channel, scope.chat_id, scope.sender))
        .unwrap_or_else(|| "delegate:global".to_string())
}

pub(super) fn delegate_event_scope(
    workspace_id: &str,
    delegate_run_id: &str,
    agent_name: &str,
    scope: Option<&DelegateScope>,
) -> MessageEventScope {
    let mut envelope = RuntimeEnvelope::delegate(workspace_id, delegate_session_key(scope), delegate_run_id)
        .with_channel(scope.map_or("delegate", |scope| scope.channel.as_str()))
        .with_agent_id(agent_name)
        // A delegate's logical task is its own run. The caller's task is lineage
        // (`parent_task_id` in the task payloads), never child authority.
        .with_task_id(delegate_run_id);
    if let Some(scope) = scope {
        envelope = envelope
            .with_sender(scope.sender.as_str())
            .with_recipient(scope.chat_id.as_str());
        if let Some(owner_id) = &scope.owner_id {
            envelope = envelope.with_owner_id(owner_id.clone());
        }
        if let Some(topic_id) = &scope.topic_id {
            envelope = envelope.with_topic_id(topic_id.clone());
        }
        if let Some(source_message_event_id) = &scope.source_message_event_id {
            envelope = envelope.with_source_message_event_id(source_message_event_id.clone());
        }
        if let Some(parent_run_id) = &scope.parent_run_id {
            envelope = envelope.with_parent_run_id(parent_run_id.clone());
        }
        if let Some(parent_session_key) = &scope.parent_session_key {
            envelope.parent_session_key = Some(parent_session_key.clone());
        }
        envelope.config_generation_id = scope.config_generation_id;
        envelope.config_source_revision = scope.config_source_revision.clone();
    }
    envelope.message_scope()
}
