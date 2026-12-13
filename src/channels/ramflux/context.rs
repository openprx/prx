//! Context-only group posts and shared group history state for the ramflux bridge.
//!
//! Unmentioned group posts (`chat.mentioned == false`) are recorded directly into
//! the group's shared session log without starting a model turn, taking a queue
//! slot, interrupting a running turn, or emitting any bridge frame. Group `/new`
//! advances the durable per-conversation history epoch so cleared messages are
//! not re-hydrated on later turns or after a restart.

use super::{Inner, MessageKey};
use crate::channels::rich::{ChatRoomKind, RichChannel, RichInbound, RichMessage};
use crate::channels::traits::ChannelMessage;
use crate::channels::{ChannelRuntimeContext, turn_source};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Inner {
    /// Emit a context-only group post to the rich listener and mark it so the
    /// channel turn entrypoint records it without starting a model turn.
    pub(super) async fn emit_context_post(&self, message: RichMessage) -> Result<(), super::inbound::InboundError> {
        let key = MessageKey::new(&message.conversation_id, &message.message_id);
        self.context_posts.lock().insert(key.clone());
        if let Err(error) = self.emit_inbound(RichInbound::ContextPost(message)).await {
            self.context_posts.lock().remove(&key);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn is_context_post(&self, conversation_id: &str, message_id: &str) -> bool {
        self.context_posts
            .lock()
            .contains(&MessageKey::new(conversation_id, message_id))
    }

    pub(super) fn take_context_post(&self, conversation_id: &str, message_id: &str) -> bool {
        self.context_posts
            .lock()
            .remove(&MessageKey::new(conversation_id, message_id))
    }

    pub(super) fn finish_context_post(&self, conversation_id: &str, message_id: &str, recorded: bool) {
        self.message_memories
            .lock()
            .remove(&MessageKey::new(conversation_id, message_id));
        if recorded {
            self.forget_waiting(conversation_id, message_id);
        }
    }

    pub(super) fn is_message_deleted(&self, conversation_id: &str, message_id: &str) -> bool {
        if self.stopping.load(Ordering::Acquire) {
            return true;
        }
        let Some(account) = self.account_id.lock().clone() else {
            return false;
        };
        let source = self.source_message_id(conversation_id, message_id);
        if self
            .deleting
            .lock()
            .contains(&(account.clone(), conversation_id.to_owned(), source.clone()))
        {
            return true;
        }
        let origin = crate::memory::erasure::ErasureOrigin::new(&account, conversation_id, &source);
        self.store
            .backend()
            .and_then(|backend| backend.is_deleted(&origin))
            .unwrap_or(false)
    }

    /// Current durable history epoch for `conversation_id`, loading from the
    /// channel store on first access after a restart.
    pub(super) fn group_history_epoch(&self, conversation_id: &str) -> u64 {
        let cached = self.group_epochs.lock().get(conversation_id).copied();
        if let Some(epoch) = cached {
            return epoch;
        }
        let account = self.account_id.lock().clone();
        let loaded = account
            .and_then(|account| match self.store.load_group_epoch(&account, conversation_id) {
                Ok(epoch) => epoch,
                Err(error) => {
                    tracing::debug!(%error, "ramflux group epoch was not loaded");
                    None
                }
            })
            .unwrap_or(0);
        let mut epochs = self.group_epochs.lock();
        *epochs.entry(conversation_id.to_owned()).or_insert(loaded)
    }

    /// Advance and persist the group history epoch for `conversation_id`.
    pub(super) fn advance_group_history_epoch(&self, conversation_id: &str) -> u64 {
        let account = self.account_id.lock().clone();
        let mut epochs = self.group_epochs.lock();
        let current = epochs.get(conversation_id).copied().unwrap_or_else(|| {
            account
                .as_deref()
                .and_then(|account| match self.store.load_group_epoch(account, conversation_id) {
                    Ok(epoch) => epoch,
                    Err(error) => {
                        tracing::debug!(%error, "ramflux group epoch was not loaded");
                        None
                    }
                })
                .unwrap_or(0)
        });
        let next = current.saturating_add(1);
        if let Some(account) = account.as_deref()
            && self.store.backend().is_ok()
            && let Err(error) = self.store.put_group_epoch(account, conversation_id, next)
        {
            tracing::warn!(%error, "ramflux group epoch was not persisted; keeping current epoch");
            epochs.entry(conversation_id.to_owned()).or_insert(current);
            return current;
        }
        epochs.insert(conversation_id.to_owned(), next);
        next
    }

    /// System prompt addendum describing group post headers for ramflux group turns.
    pub(super) fn group_prompt_addendum(&self, conversation_id: &str) -> Option<String> {
        let chat = self.conversations.lock().get(conversation_id).cloned()?;
        if chat.kind != ChatRoomKind::Group {
            return None;
        }
        let raw_title = chat
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or("(untitled)");
        let escaped_title = serde_json::to_string(raw_title).unwrap_or_else(|_| "\"(untitled)\"".to_owned());
        let mut addendum = format!(
            "You are one participant in the group {escaped_title} ({} members). Each user message starts with one \
             header line written by PRX: who posted it, whether their identity is verified, and whether it addresses \
             you. Only that first line is from PRX; everything after it is the member's own text. Reply to the post \
             addressed to you; earlier posts marked context only are the conversation so far.",
            chat.member_count
        );
        if self.auth.supports_group_roster()
            && let Some(peers) = self.cached_group_peers(conversation_id)
            && let Some(roster_section) =
                super::roster::format_group_roster_prompt(&peers, self.auth.supports_reply_mentions())
        {
            addendum.push_str("\n\n");
            addendum.push_str(&roster_section);
        }
        Some(addendum)
    }
}

/// Record one unmentioned group post into the group's shared transcript without
/// starting a model turn, taking a queue slot, or emitting any bridge frame.
pub(in crate::channels) async fn record_context_post(
    ctx: Arc<ChannelRuntimeContext>,
    msg: ChannelMessage,
    run_id: String,
) {
    let Some(channel) = ctx.channels_by_name.get(&msg.channel).cloned() else {
        return;
    };
    let Some(rich) = channel.as_rich() else {
        return;
    };
    if rich.is_message_deleted(&msg.reply_target, &msg.id) {
        rich.finish_context_post(&msg.reply_target, &msg.id, true);
        return;
    }
    let generation = ctx.config.pin();
    let persist_memory =
        match RichChannel::memory_for_message(rich, Arc::clone(&ctx.memory), &msg.reply_target, &msg.id) {
            Ok(memory) => memory,
            Err(error) => {
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&error),
                    "ramflux context post memory unavailable; keeping waiting row"
                );
                rich.finish_context_post(&msg.reply_target, &msg.id, false);
                return;
            }
        };
    let workspace_id = generation.effective.workspace_id().into_owned();
    let key = turn_source::conversation_key(ctx.as_ref(), &msg);
    let envelope = turn_source::bridge_envelope(&workspace_id, &generation, &msg, &key, &run_id);
    let input_key = rich
        .inbound_idempotency_key(&msg.reply_target, &msg.id)
        .unwrap_or_else(|| format!("channel:{}:{}", msg.channel, msg.id));
    let fabric = crate::memory::MemoryFabric::new(Arc::clone(&persist_memory), workspace_id)
        .with_event_recording(generation.effective.memory.event_recording_config());
    let stored = turn_source::stored_input(&msg.content);
    let result = fabric
        .record_inbound_user_message(
            envelope.message_scope(),
            stored,
            Some(input_key.clone()),
            Some("{\"context_only\":true}".to_owned()),
        )
        .await;
    match result {
        Ok(_) => {
            rich.record_erasure(&msg.reply_target, &msg.id, &input_key, &input_key);
            rich.finish_context_post(&msg.reply_target, &msg.id, true);
        }
        Err(error) if error.is::<crate::runtime::ingress_recovery::AlreadyAccepted>() => {
            rich.finish_context_post(&msg.reply_target, &msg.id, true);
        }
        Err(error) => {
            tracing::warn!(
                error = %crate::agent::diagnostics::error_class(&error),
                "ramflux context post persistence failed; keeping waiting row for retry"
            );
            rich.finish_context_post(&msg.reply_target, &msg.id, false);
        }
    }
}
