//! Rich channel extension types.
//!
//! These types carry identity, surfaces, tasks, and tool progress that do not
//! fit in [`ChannelMessage`]. They do not perform IO. Only the ramflux channel
//! implements [`RichChannel`]; every method has a default except the two that
//! define the bridge.

use super::traits::{Channel, ChannelMessage, ChatKind};
use crate::agent::turn_contracts::ApprovalResolver;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Who sent an inbound ramflux event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sender {
    pub principal_id: String,
    pub device_id: String,
    pub kind: SenderKind,
    #[serde(default)]
    pub display_name: Option<String>,
    pub trust: Trust,
    pub is_self: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    Human,
    HeadlessAi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    Unverified,
    Verified,
    Stale,
}

/// Conversation the event belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chat {
    pub conversation_id: String,
    pub kind: ChatRoomKind,
    #[serde(default)]
    pub title: Option<String>,
    pub member_count: u32,
    pub mentioned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRoomKind {
    Dm,
    Group,
}

/// Encrypted object reference. Bytes are fetched with `attachment.fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentRef {
    pub object_id: String,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub name: Option<String>,
    pub sha256: String,
}

/// One declarative surface block. `data` is kind-specific and untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceBlock {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// A button or other declarative action. No code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub risk: Option<String>,
    #[serde(default)]
    pub disabled_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceOp {
    Create,
    Patch,
    StreamAppend,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEventKind {
    Started,
    Progress,
    Finished,
    Failed,
}

/// Tool progress projected from the agent loop. Summaries are already redacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolEvent {
    pub kind: ToolEventKind,
    pub tool_call_id: String,
    pub tool_name: String,
    pub iteration: u64,
    pub duration_ms: Option<u64>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    Started,
    Thinking,
    ToolRunning,
    AwaitingApproval,
    /// The provider asked the turn to wait (rate limit, overload, circuit
    /// open or a shared cool-down); sent only through
    /// [`RichChannel::send_provider_wait`], with the wait and its end.
    ProviderWaiting,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnError {
    pub code: String,
    pub message: String,
}

/// Typed turn lifecycle notice. `message` is an operator code, never user content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStatus {
    pub conversation_id: String,
    pub turn_id: String,
    pub state: TurnState,
    pub error: Option<TurnError>,
    /// prx decision id when `state` is [`TurnState::AwaitingApproval`].
    pub approval_id: Option<String>,
}

/// Inbound user message mapped onto the existing channel pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichMessage {
    pub(crate) reservation: Option<Arc<super::ramflux::turn_ids::Reservation>>,
    pub conversation_id: String,
    pub message_id: String,
    pub sender: Sender,
    pub chat: Chat,
    pub text: String,
    pub attachments: Vec<AttachmentRef>,
    pub reply_target: Option<String>,
    pub timestamp_ms: u64,
}

/// Prefix of every PRX-authored group post header line.
pub const GROUP_POST_HEADER_PREFIX: &str = "[group post | ";

/// Maximum Unicode scalar values kept for a sender display name in a group header.
const GROUP_DISPLAY_NAME_MAX_CHARS: usize = 64;

/// Maximum Unicode scalar values kept for a sender principal id in a group header.
const GROUP_PRINCIPAL_ID_MAX_CHARS: usize = 128;

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_none() {
        return prefix;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = prefix.chars().take(keep).collect();
    out.push('…');
    out
}

fn sanitize_header_field(value: &str) -> String {
    value.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect()
}

const fn trust_label(trust: Trust) -> &'static str {
    match trust {
        Trust::Verified => "verified",
        Trust::Unverified => "unverified",
        Trust::Stale => "stale",
    }
}

/// Insert a zero-width space after `[` on any line of untrusted sender text
/// that starts with `[group post`, so a group member cannot forge a PRX header.
fn escape_forged_group_headers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("[group post") {
            let leading = line.len().saturating_sub(trimmed.len());
            if let Some((prefix, rest)) = line.split_at_checked(leading) {
                out.push_str(prefix);
                out.push('[');
                out.push('\u{200B}');
                if let Some(after_bracket) = rest.strip_prefix('[') {
                    out.push_str(after_bracket);
                }
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Format one group post with a PRX-authored attribution header on line 1,
/// followed by the escaped sender text and, for context-only posts, one
/// reference line per unfetched attachment.
#[must_use]
pub fn format_group_post(sender: &Sender, chat: &Chat, text: &str, context_attachments: &[AttachmentRef]) -> String {
    let raw_name = sender
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("(no name)");
    let display_name = truncate_chars(raw_name, GROUP_DISPLAY_NAME_MAX_CHARS);
    let escaped_name = serde_json::to_string(&display_name).unwrap_or_else(|_| "\"(no name)\"".to_owned());
    let principal = truncate_chars(
        &sanitize_header_field(&sender.principal_id),
        GROUP_PRINCIPAL_ID_MAX_CHARS,
    );
    let trust = trust_label(sender.trust);
    let addressing = if chat.mentioned {
        "addressed to you"
    } else {
        "context only"
    };
    let mut out = format!(
        "{GROUP_POST_HEADER_PREFIX}from {escaped_name} | principal {principal} | trust {trust} | {addressing}]\n"
    );
    out.push_str(&escape_forged_group_headers(text));
    if !chat.mentioned {
        for attachment in context_attachments {
            let raw_label = attachment
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(attachment.object_id.as_str());
            let inert_label = crate::multimodal::make_media_markers_inert(raw_label);
            let escaped_label =
                serde_json::to_string(inert_label.as_ref()).unwrap_or_else(|_| "\"attachment\"".to_owned());
            let sanitized_mime = sanitize_header_field(&attachment.mime);
            let inert_mime = crate::multimodal::make_media_markers_inert(&sanitized_mime);
            out.push('\n');
            out.push_str(&format!(
                "[attachment {escaped_label} {inert_mime} {} bytes | not fetched: posted without addressing you]",
                attachment.size
            ));
        }
    }
    out
}

/// Return the sender text after a PRX-authored group post header, or `content`
/// unchanged when no header is present.
#[must_use]
pub fn group_post_body(content: &str) -> &str {
    if content.starts_with(GROUP_POST_HEADER_PREFIX) {
        content.split_once('\n').map_or("", |(_, body)| body)
    } else {
        content
    }
}

impl RichMessage {
    /// Project this message onto [`ChannelMessage`].
    ///
    /// `sender` is the principal id, `reply_target` is the conversation id,
    /// and `chat_kind` follows [`Chat::kind`]. Group posts carry a PRX-authored
    /// attribution header on line 1 (and reference lines for unfetched
    /// attachments when `chat.mentioned` is false).
    #[must_use]
    pub fn to_channel_message(&self) -> ChannelMessage {
        let chat_kind = match self.chat.kind {
            ChatRoomKind::Dm => ChatKind::Dm,
            ChatRoomKind::Group => ChatKind::Group,
        };
        let content = match self.chat.kind {
            ChatRoomKind::Dm => self.text.clone(),
            ChatRoomKind::Group => {
                let context_attachments = if self.chat.mentioned {
                    &[][..]
                } else {
                    self.attachments.as_slice()
                };
                format_group_post(&self.sender, &self.chat, &self.text, context_attachments)
            }
        };
        ChannelMessage {
            id: self.message_id.clone(),
            sender: self.sender.principal_id.clone(),
            reply_target: self.conversation_id.clone(),
            content,
            channel: "ramflux".to_string(),
            timestamp: self.timestamp_ms,
            chat_kind,
            chat_title: self.chat.title.clone(),
            sender_display: self.sender.display_name.clone(),
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: self.chat.mentioned,
            is_group_hint: chat_kind == ChatKind::Group,
            sender_is_bot: self.sender.kind == SenderKind::HeadlessAi,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceActionInbound {
    pub(crate) derived_message_id: String,
    pub(crate) reservation: Option<Arc<super::ramflux::turn_ids::Reservation>>,
    pub conversation_id: String,
    pub sender: Sender,
    pub surface_id: String,
    pub version: u64,
    pub surface_hash: String,
    pub action_id: String,
    pub values: serde_json::Value,
    pub args_hash: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEventInbound {
    pub conversation_id: String,
    pub sender: Sender,
    pub task_id: String,
    pub version: u64,
    pub kind: String,
    pub body: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    AgentAdded,
    AgentRemoved,
    AgentRevoked,
    MemberJoined,
    MemberLeft,
    ConversationRenamed,
    AgentOffline,
    AgentOnline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlInbound {
    pub conversation_id: String,
    pub kind: ControlKind,
    pub actor: Option<Sender>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDeletedInbound {
    pub conversation_id: String,
    pub message_id: String,
    pub deleted_by: Sender,
    pub timestamp_ms: u64,
}

/// Events the agent-host delivers to prx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichInbound {
    Message(RichMessage),
    ContextPost(RichMessage),
    SurfaceAction(SurfaceActionInbound),
    TaskEvent(TaskEventInbound),
    Control(ControlInbound),
    MessageDeleted(MessageDeletedInbound),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub text: String,
    pub is_final: bool,
    pub reply_target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub op: SurfaceOp,
    pub surface_id: String,
    pub version: u64,
    pub base_hash: Option<String>,
    pub blocks: Option<Vec<SurfaceBlock>>,
    pub actions: Option<Vec<SurfaceAction>>,
    pub ops: Option<serde_json::Value>,
    pub block_id: Option<String>,
    pub text_delta: Option<String>,
    pub is_final: Option<bool>,
    pub fallback_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStep {
    pub id: String,
    pub title: String,
    pub state: String,
    pub needs_me: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskUpdateReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub task_id: String,
    pub version: u64,
    pub state: String,
    pub steps: Vec<TaskStep>,
    pub result_ref: Option<String>,
    pub result_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProposeReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub task_id: String,
    pub title: String,
    pub steps: Vec<TaskStep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub bytes_b64: Option<String>,
    pub stream_id: Option<String>,
    pub mime: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypingReply {
    pub conversation_id: String,
    pub turn_id: String,
    pub on: bool,
}

/// Outbound rich reply. Every variant carries the turn that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichReply {
    Text(TextReply),
    Surface(SurfaceReply),
    TaskUpdate(TaskUpdateReply),
    TaskPropose(TaskProposeReply),
    Attachment(AttachmentReply),
    Typing(TypingReply),
    Status(TurnStatus),
}

/// What a channel that keeps a waiting turn visibly alive knows of the
/// turn's frames: see [`RichChannel::turn_keepalive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnKeepalive {
    /// Silence after which a turn waiting on its provider repeats `thinking`.
    pub interval: std::time::Duration,
    /// When the turn's latest frame was sent (its bind time before any).
    pub last_frame: tokio::time::Instant,
    /// When the turn's latest content frame (`reply.*` other than typing)
    /// was sent, if any.
    pub last_content: Option<tokio::time::Instant>,
}

/// Extension implemented by channels that speak structured turns.
///
/// `Arc<dyn Channel>` reaches this through [`Channel::as_rich`]. Channels that
/// do not implement it keep every default.
#[async_trait]
pub trait RichChannel: Channel {
    /// Receive structured inbound events until the channel stops.
    async fn listen_rich(&self, tx: mpsc::Sender<RichInbound>) -> anyhow::Result<()>;

    /// Send one structured reply on the bridge.
    async fn send_rich(&self, reply: &RichReply) -> anyhow::Result<()>;

    /// Whether the peer of `conversation_id` shows provider waits as a turn
    /// state. A channel that does not keeps every turn's frames as they are.
    fn shows_provider_waits(&self, _conversation_id: &str) -> bool {
        false
    }

    /// Tell the peer that turn `turn_id` waits `wait_ms` for the provider,
    /// until `retry_at`. Sent only when [`Self::shows_provider_waits`].
    async fn send_provider_wait(
        &self,
        _conversation_id: &str,
        _turn_id: &str,
        _wait_ms: u64,
        _retry_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    /// The frame marks of live turn `turn_id` when this channel repeats
    /// `turn.status` `thinking` while the turn waits on a silent provider.
    /// `None` (the default, or an unbound turn): no keepalive is sent.
    fn turn_keepalive(&self, _conversation_id: &str, _turn_id: &str) -> Option<TurnKeepalive> {
        None
    }

    /// Resolver for supervised tool calls. `None` keeps the caller's default.
    fn approval_resolver(&self) -> Option<Arc<dyn ApprovalResolver>> {
        None
    }

    /// Forward one tool-loop event. The default ignores it.
    async fn on_tool_event(&self, _event: &ToolEvent) {}

    /// Project a declarative A2UI descriptor produced by `render_ui` onto a
    /// channel surface. The default ignores it.
    async fn on_a2ui_surface(
        &self,
        _conversation_id: &str,
        _turn_id: &str,
        _call_id: &str,
        _surface_json: &str,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    /// Register the cancellation token for a live turn.
    fn bind_turn(&self, _conversation_id: &str, _turn_id: &str, _token: tokio_util::sync::CancellationToken) {}

    /// Drop a turn registration. Cancelling is separate.
    fn unbind_turn(&self, _conversation_id: &str, _turn_id: &str) {}

    /// Supervised channels force a tool call to ask this resolver.
    fn forces_tool_approval(&self) -> bool {
        false
    }

    /// Host-enforced turn budget. `None` leaves the caller unchanged.
    fn turn_budget(&self) -> Option<std::time::Duration> {
        None
    }

    /// Account persona prepended to the channel system prompt.
    fn augment_prompt(&self, prompt: &str, _conversation_id: &str) -> String {
        prompt.to_string()
    }

    /// Optional model override from the account persona.
    fn preferred_model(&self) -> Option<String> {
        None
    }

    /// Optional provider override from the account persona.
    fn preferred_provider(&self) -> Option<String> {
        None
    }

    /// Memory view for this conversation. The default is the process memory.
    fn memory_for_turn(
        &self,
        inner: std::sync::Arc<dyn crate::memory::Memory>,
        _conversation_id: &str,
    ) -> std::sync::Arc<dyn crate::memory::Memory> {
        inner
    }

    fn record_history_session(&self, _conversation_id: &str, _session: &str) {}

    async fn hydrate_history(&self, _conversation_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Optional transport namespace for durable input receipts.
    fn inbound_idempotency_key(&self, _conversation_id: &str, _message_id: &str) -> Option<String> {
        None
    }

    /// Bind all derived writes to the input's transactional erase origin.
    fn memory_for_message(
        &self,
        inner: std::sync::Arc<dyn crate::memory::Memory>,
        conversation_id: &str,
        _message_id: &str,
    ) -> anyhow::Result<std::sync::Arc<dyn crate::memory::Memory>> {
        Ok(self.memory_for_turn(inner, conversation_id))
    }

    /// Fetch inbound attachments for `message_id` and append multimodal parts.
    async fn enrich_inbound(&self, content: &str, _conversation_id: &str, _message_id: &str) -> String {
        content.to_string()
    }

    /// Record a key so a later delete can forget it. The default keeps nothing.
    fn record_erasure(&self, _conversation_id: &str, _message_id: &str, _memory_key: &str, _history_key: &str) {}

    fn accepts_message(&self, _conversation_id: &str, _message_id: &str) -> bool {
        true
    }

    /// Release pre-bind ownership when the dispatcher refuses a message.
    fn reject_slot(&self, _conversation_id: &str, _message_id: &str) {}

    /// Mark that this turn owns the queue slot admitted for `message_id`.
    fn claim_slot(&self, _conversation_id: &str, _message_id: &str, _turn_id: &str) {}

    /// Acquire a slot unless its pre-bind owner was revoked or dropped.
    /// Existing implementers retain their [`Self::claim_slot`] hook and behavior.
    fn try_claim_slot(&self, conversation_id: &str, message_id: &str, turn_id: &str) -> bool {
        self.claim_slot(conversation_id, message_id, turn_id);
        true
    }

    /// Project the final answer as one markdown surface. Invalid surfaces are skipped.
    async fn project_final_surface(&self, _conversation_id: &str, _turn_id: &str, _text: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Take and clear the context-only marker for `(conversation_id, message_id)`.
    /// When `true`, the message is recorded into shared group history only and
    /// does not start a model turn.
    fn take_context_post(&self, _conversation_id: &str, _message_id: &str) -> bool {
        false
    }

    /// Release per-message state after a context-only post recording attempt.
    /// When `recorded` is `true`, the durable waiting row is also removed.
    fn finish_context_post(&self, _conversation_id: &str, _message_id: &str, _recorded: bool) {}

    /// Whether `(conversation_id, message_id)` has been deleted or tombstoned.
    fn is_message_deleted(&self, _conversation_id: &str, _message_id: &str) -> bool {
        false
    }

    /// Current durable history epoch for a group conversation (`0` initially).
    fn group_history_epoch(&self, _conversation_id: &str) -> u64 {
        0
    }

    /// Clear a group conversation's shared history by advancing its durable
    /// epoch and dropping any stashed attachments for `message_id`.
    fn clear_group_history(&self, _conversation_id: &str, _message_id: &str) {}

    /// Attach process stores so a delete can reach history and memory.
    fn attach_stores(
        &self,
        _memory: std::sync::Arc<dyn crate::memory::Memory>,
        _histories: std::sync::Arc<
            parking_lot::Mutex<std::collections::HashMap<String, Vec<crate::providers::ChatMessage>>>,
        >,
    ) {
    }
}
