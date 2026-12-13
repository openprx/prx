//! Turn hooks the ramflux channel installs on a real prx turn.
//!
//! Persona, attachment fetch, the final surface, and message deletion all
//! live here so the channel module stays a session object.

use super::Inner;
use super::protocol::AttachmentRefusedCode;
use crate::channels::rich::{RichReply, SurfaceBlock, SurfaceOp, SurfaceReply};

/// Fetch structured attachments for `message_id` and append multimodal parts.
///
/// Ids come from the inbound attachment list, never from free text. Fetched
/// bytes are used only when they match the declared `size` and, when one is
/// declared, the `sha256`. Image bytes become an `[IMAGE:data:…]` part.
/// Text-like bytes become a named text part. Anything else is a typed stub
/// with size and sha256.
pub(super) async fn enrich_inbound(
    channel: &super::RamfluxChannel,
    content: &str,
    conversation_id: &str,
    message_id: &str,
) -> String {
    channel.inner.prefetch_group_peers(conversation_id).await;
    let attachments = channel.take_attachments(conversation_id, message_id);
    if attachments.is_empty() {
        return content.to_string();
    }
    let cap = channel.config().attachment_fetch.max_bytes;
    let cancelled = turn_token(&channel.inner);
    let names = super::inbox::file_names(&attachments);
    let mut parts = vec![content.to_string()];
    // Every attachment, in list order, one fetch at a time. A cancelled turn
    // (`turn.cancel`, its budget) ends a pending fetch at once; nothing of a
    // fetch that did not finish reaches the turn.
    for (attachment, file_name) in attachments.iter().zip(&names) {
        let max_bytes = cap.unwrap_or(attachment.size);
        let fetch = channel.fetch_and_save(
            &attachment.object_id,
            max_bytes,
            Some(attachment),
            Some(file_name.as_str()),
        );
        let fetched = match &cancelled {
            Some(token) => tokio::select! {
                biased;
                () = token.cancelled() => Err(anyhow::anyhow!("turn cancelled")),
                fetched = fetch => fetched,
            },
            None => fetch.await,
        };
        // The refusal the host is told about, when verification refused it.
        let mut refused = None;
        let saved = match fetched {
            Ok((super::FetchedAttachment::Bytes(bytes), saved)) => {
                parts.push(render_attachment(attachment, &bytes));
                saved
            }
            Ok((super::FetchedAttachment::Stored { size, sha256 }, saved)) => {
                parts.push(render_stored(attachment, size, &sha256));
                saved
            }
            Err(error) if error.is::<NotUsed>() => {
                refused = error.downcast_ref::<NotUsed>().map(|not_used| not_used.0);
                let code = refused.map_or("attachment_not_used", AttachmentRefusedCode::as_str);
                tracing::warn!(code, "ramflux attachment was not used");
                let name = crate::multimodal::make_media_markers_inert(
                    attachment.name.as_deref().unwrap_or(attachment.object_id.as_str()),
                );
                parts.push(format!("[attachment {name} was not used: {code}]"));
                None
            }
            Err(error) => {
                refused = error
                    .downcast_ref::<super::object_ref::ObjectRefused>()
                    .map(|object| object.code);
                tracing::debug!(
                    error = %error,
                    object_len = attachment.object_id.len(),
                    "ramflux attachment was not fetched"
                );
                let object_id = crate::multimodal::make_media_markers_inert(&attachment.object_id);
                parts.push(format!("[attachment {object_id} was not fetched]"));
                None
            }
        };
        if let Some(code) = refused {
            super::outbound::send_attachment_refused(&channel.inner, &attachment.object_id, code).await;
        }
        match saved {
            Some(path) => parts.push(render_saved(attachment, &path)),
            // No copy this time: none from an earlier run stays either.
            None => super::inbox::forget(&channel.inner, conversation_id, file_name),
        }
    }
    parts.join("\n")
}

/// Cancellation token of the active turn, bound before its input is enriched.
fn turn_token(inner: &Inner) -> Option<tokio_util::sync::CancellationToken> {
    let turn = crate::channels::rich_turn::active_turn()?;
    inner
        .turns
        .lock()
        .get(&turn.conversation_id)?
        .iter()
        .find(|slot| slot.turn_id == turn.turn_id)
        .map(|slot| slot.token.clone())
}

/// Render one fetched attachment for the turn. Its name, id and text are host
/// data, so any media marker in them is made inert; only the `[IMAGE:data:…]`
/// part built here from the fetched bytes stays live.
fn render_attachment(attachment: &crate::channels::rich::AttachmentRef, bytes: &[u8]) -> String {
    let name = crate::multimodal::make_media_markers_inert(
        attachment.name.as_deref().unwrap_or(attachment.object_id.as_str()),
    );
    let mime = attachment.mime.as_str();
    // The mime is written into the marker, so only a plain media type may
    // open one: a `]` or `[` in it could close the marker and open another.
    if mime.starts_with("image/") && is_plain_media_type(mime) {
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
        return format!("[IMAGE:data:{mime};base64,{encoded}]");
    }
    if is_text_mime(mime) {
        let text = String::from_utf8_lossy(bytes);
        let text = crate::multimodal::make_media_markers_inert(&text);
        return format!("[attachment {name}]\n{text}");
    }
    let digest = sha256_hex(bytes);
    let mime = crate::multimodal::make_media_markers_inert(mime);
    format!("[attachment {name} type={mime} size={} sha256={digest}]", bytes.len())
}

/// The line for a verified attachment too large to read into memory: its
/// name, type, size and digest; the content is not shown.
fn render_stored(attachment: &crate::channels::rich::AttachmentRef, size: u64, sha256: &str) -> String {
    let name = crate::multimodal::make_media_markers_inert(
        attachment.name.as_deref().unwrap_or(attachment.object_id.as_str()),
    );
    let mime = crate::multimodal::make_media_markers_inert(attachment.mime.as_str());
    format!("[attachment {name} type={mime} size={size} sha256={sha256}]")
}

/// The line naming the plain copy of a verified attachment, by its path
/// relative to the workspace (the path the file tools take as given). The
/// path is built from hashes and an inert file name; it is made inert again
/// here like every other host-derived text.
fn render_saved(attachment: &crate::channels::rich::AttachmentRef, path: &str) -> String {
    let name = crate::multimodal::make_media_markers_inert(
        attachment.name.as_deref().unwrap_or(attachment.object_id.as_str()),
    );
    let path = crate::multimodal::make_media_markers_inert(path);
    format!("[attachment {name} saved at {path}]")
}

/// Fetched bytes that did not match the inbound declaration, with the code
/// (`attachment_size_mismatch` or `attachment_digest_mismatch`).
#[derive(Debug, thiserror::Error)]
#[error("{}", .0.as_str())]
pub(super) struct NotUsed(pub AttachmentRefusedCode);

/// Check fetched bytes against what the inbound message declared: the length
/// against `size`, the digest against `sha256` when one is given (an empty
/// value declares none).
///
/// # Errors
///
/// Returns [`NotUsed`] with `attachment_size_mismatch` or
/// `attachment_digest_mismatch`.
pub(super) fn verify_fetched(attachment: &crate::channels::rich::AttachmentRef, bytes: &[u8]) -> Result<(), NotUsed> {
    if u64::try_from(bytes.len()).ok() != Some(attachment.size) {
        return Err(NotUsed(AttachmentRefusedCode::SizeMismatch));
    }
    let declared = attachment.sha256.trim();
    if !declared.is_empty() && !declared.eq_ignore_ascii_case(&sha256_hex(bytes)) {
        return Err(NotUsed(AttachmentRefusedCode::DigestMismatch));
    }
    Ok(())
}

fn is_plain_media_type(mime: &str) -> bool {
    mime.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'+' | b'-'))
}

fn is_text_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/pdf"
        || mime.ends_with("+json")
        || mime.ends_with("/markdown")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Best-effort markdown surface. An invalid surface is skipped.
///
/// # Errors
///
/// Returns an error only when a valid surface cannot be written.
pub(super) async fn project_final_surface(
    inner: &Inner,
    conversation_id: &str,
    turn_id: &str,
    text: &str,
) -> anyhow::Result<()> {
    if text.trim().is_empty() || inner.is_group_conversation(conversation_id) {
        return Ok(());
    }
    let surface = SurfaceReply {
        conversation_id: conversation_id.to_string(),
        turn_id: turn_id.to_string(),
        op: SurfaceOp::Create,
        surface_id: format!("final-{turn_id}"),
        version: 1,
        base_hash: None,
        blocks: Some(vec![SurfaceBlock {
            id: "body".to_string(),
            kind: "Markdown".to_string(),
            data: serde_json::json!({"text": text}),
        }]),
        actions: None,
        ops: None,
        block_id: None,
        text_delta: None,
        is_final: Some(true),
        fallback_text: Some(text.to_string()),
    };
    if super::surface_schema::validate(
        &surface,
        &inner.config.surface_limits,
        &inner.config.allowed_block_types,
    )
    .is_err()
    {
        tracing::debug!("ramflux final surface skipped");
        return Ok(());
    }
    super::outbound::send_reply(inner, &RichReply::Surface(surface)).await
}

/// Erase files and scoped memory rows for one message. Message-event rows are
/// deleted by the eraser task, not here.
pub(super) async fn erase_local(
    inner: &Inner,
    account_id: &str,
    conversation_id: &str,
    message_id: &str,
) -> Result<(), String> {
    let persona = inner.persona.lock().clone();
    let scope = super::accounts::memory_scope(persona.as_ref(), account_id, conversation_id);
    let entry = super::erase_index::load(&inner.store, &inner.crypto, account_id, conversation_id, message_id)?;
    super::erase::erase_message(&inner.store, account_id, &scope, message_id).map_err(|error| error.to_string())?;
    if let Some(entry) = &entry {
        for object_id in &entry.media_ids {
            super::erase::erase_media(&inner.store, account_id, conversation_id, object_id)
                .map_err(|error| error.to_string())?;
        }
    }
    // The plain copies: those the index names, then the message's whole
    // inbox directory (it holds nothing else).
    let inbox_files: Vec<&str> = entry
        .iter()
        .flat_map(|entry| entry.media_ids.iter())
        .filter_map(|media_id| super::inbox::file_of_media_id(media_id))
        .collect();
    super::erase::erase_inbox_message(&inner.store, account_id, conversation_id, message_id, &inbox_files)
        .map_err(|error| error.to_string())?;
    if let Some(tracked) = inner.take_tracked(conversation_id, message_id) {
        for object_id in &tracked.objects {
            super::erase::erase_media(&inner.store, account_id, conversation_id, object_id)
                .map_err(|error| error.to_string())?;
        }
    }
    refresh_history(inner, account_id, conversation_id).await?;
    Ok(())
}

/// Reload by persisted row identity after erasure, never by vector offsets.
pub(super) async fn refresh_history(inner: &Inner, account: &str, conversation: &str) -> Result<(), String> {
    let Some(memory) = inner.attached_memory.lock().clone() else {
        return Err("memory is not attached".to_owned());
    };
    let scoped = inner.scoped_memory(memory, account, conversation);
    let principal = crate::memory::MemoryPrincipal {
        workspace_id: inner.workspace_id.clone(),
        agent_id: None,
        persona_id: None,
        session_key: None,
        channel: Some("ramflux".to_owned()),
        sender: None,
        owner_id: None,
        require_owner_match: false,
        legacy_session_key: None,
        agent_partition: None,
    };
    let loaded = scoped
        .load_recent_conversation_histories(
            &principal,
            super::super::MAX_CHANNEL_HISTORY,
            super::super::MAX_HYDRATED_SESSIONS,
        )
        .await
        .map_err(|error| error.to_string())?;
    let old = inner.history_sessions.lock().remove(conversation).unwrap_or_default();
    let current = loaded.keys().cloned().collect();
    inner.history_sessions.lock().insert(conversation.to_owned(), current);
    let histories = inner.histories.lock().clone();
    if let Some(histories) = histories {
        let mut histories = histories.lock();
        for session in old {
            histories.remove(&session);
        }
        for (session, turns) in loaded {
            histories.insert(
                session,
                turns
                    .into_iter()
                    .map(|turn| crate::agent::turn_contracts::stored_turn_message(turn.role, turn.content))
                    .collect(),
            );
        }
    }
    Ok(())
}

/// Admission fence of one revocation erase: the conversation being erased,
/// or the whole account when `conversation` is `None`. Released on drop.
struct RevocationPause<'a> {
    inner: &'a Inner,
    conversation: Option<String>,
}
impl<'a> RevocationPause<'a> {
    fn hold(inner: &'a Inner, conversation: Option<&str>) -> Self {
        match conversation {
            Some(conversation) => {
                let mut revoking = inner.revoking.lock();
                let count = revoking.entry(conversation.to_owned()).or_insert(0);
                *count = count.saturating_add(1);
            }
            None => {
                inner.revoking_all.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
        Self {
            inner,
            conversation: conversation.map(str::to_owned),
        }
    }
}
impl Drop for RevocationPause<'_> {
    fn drop(&mut self) {
        let Some(conversation) = self.conversation.as_deref() else {
            self.inner
                .revoking_all
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            return;
        };
        let mut revoking = self.inner.revoking.lock();
        if let Some(count) = revoking.get_mut(conversation) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                revoking.remove(conversation);
            }
        }
    }
}

/// Revoke the configured retrieval scope, including events and ingress receipts.
pub(super) async fn erase_conversation_scope(
    inner: &Inner,
    conversation: &str,
    whole_account: bool,
) -> Result<(), String> {
    let account = inner
        .account_id
        .lock()
        .clone()
        .ok_or_else(|| "bridge account missing".to_owned())?;
    let backend = inner.store.backend().map_err(|error| error.to_string())?;
    let memory = inner
        .attached_memory
        .lock()
        .clone()
        .ok_or_else(|| "memory is not attached".to_owned())?;
    let across = whole_account
        || inner
            .persona
            .lock()
            .as_ref()
            .is_some_and(|persona| persona.cross_conversation_retrieval);
    let (conversations, _pause) = {
        let _admission = inner.admission.lock();
        let pause = RevocationPause::hold(inner, (!across).then_some(conversation));
        let conversations: Vec<String> = if across {
            inner
                .tracked
                .lock()
                .values()
                .map(|tracked| tracked.conversation_id.clone())
                .chain(inner.turns.lock().keys().cloned())
                .chain(inner.history_sessions.lock().keys().cloned())
                .collect()
        } else {
            vec![conversation.to_owned()]
        };
        (conversations, pause)
    };
    for conv in &conversations {
        let runs = inner
            .turns
            .lock()
            .get(conv)
            .map(|slots| slots.iter().map(|slot| slot.turn_id.clone()).collect::<Vec<_>>())
            .unwrap_or_default();
        inner.rpc.fence_turns(&runs);
        inner.cancel_conversation(conv);
    }
    loop {
        let changed = inner.turns_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if !conversations.iter().any(|conv| {
            inner
                .slot_turns
                .lock()
                .values()
                .any(|key| &key.key.conversation == conv)
        }) {
            break;
        }
        changed.await;
    }
    let origin = crate::memory::erasure::ErasureOrigin::new(&account, conversation, "");
    let origins = super::eraser::storage(backend.clone(), move |store| {
        store.origins(
            &origin.account,
            if across {
                None
            } else {
                Some(origin.conversation.as_str())
            },
        )
    })
    .await?;
    for origin in &origins {
        super::eraser::fence_runs(inner, backend.clone(), origin.clone()).await?;
        let origin = origin.clone();
        super::eraser::storage(backend.clone(), move |store| {
            store.begin_delete(&origin).and_then(|()| store.erase_rows(&origin))
        })
        .await?;
    }
    memory.checkpoint_wal().await.map_err(|error| error.to_string())?;
    for conv in &conversations {
        inner.group_epochs.lock().remove(conv);
        inner.bot_hops.lock().remove(conv);
        inner.conversations.lock().remove(conv);
        inner.invalidate_group_roster(conv);
        inner.context_posts.lock().retain(|key| key.conversation != *conv);
        refresh_history(inner, &account, conv).await?;
        super::erase::erase_conversation(&inner.store, &account, conv).map_err(|error| error.to_string())?;
    }
    if across {
        inner.bot_hops.lock().clear();
        inner.clear_group_rosters();
    }
    for origin in origins {
        super::eraser::storage(backend.clone(), move |store| store.finish_delete(&origin)).await?;
    }
    Ok(())
}
