use super::{
    MEDIA_RESOLVE_POLL_INTERVAL, MEDIA_RESOLVE_TIMEOUT, WACLI_SESSION_DB_FILE, WacliChannelConfig, WacliMedia,
    WacliParsedMessage,
};
use crate::media::{MediaArtifactOwner, MediaCategory, TypeHint};
use anyhow::{Context, Result};
use rusqlite::{OpenFlags, OptionalExtension};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn read_chat_title_from_store(store_dir: &str, chat_id: &str) -> Result<Option<String>> {
    let db_path = Path::new(store_dir).join("wacli.db");
    let conn = rusqlite::Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open wacli metadata database read-only: {}", db_path.display()))?;
    let title = conn
        .query_row(
            "SELECT name
             FROM chats
             WHERE jid = ?1 AND TRIM(name) <> ''
             UNION ALL
             SELECT name
             FROM groups
             WHERE jid = ?1 AND TRIM(name) <> ''
               AND NOT EXISTS (
                   SELECT 1 FROM chats WHERE jid = ?1 AND TRIM(name) <> ''
               )
             LIMIT 1",
            [chat_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .context("query wacli chat title")?;
    Ok(title
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

pub(super) async fn resolve_chat_title(
    msg: &WacliParsedMessage,
    cfg: &WacliChannelConfig,
    is_group: bool,
) -> Option<String> {
    let payload_title = msg.chat_name.trim();
    if !payload_title.is_empty() {
        return Some(payload_title.to_string());
    }
    if !is_group {
        return None;
    }

    let store_dir = cfg.store_dir.as_deref()?.trim();
    if store_dir.is_empty() {
        return None;
    }
    let store_dir = store_dir.to_string();
    let chat_id = msg.chat.trim().to_string();
    match crate::runtime::blocking::spawn_blocking(move || read_chat_title_from_store(&store_dir, &chat_id)).await {
        Ok(Ok(title)) => title,
        Ok(Err(error)) => {
            tracing::debug!("wacli: failed to resolve chat title from read-only store: {error}");
            None
        }
        Err(error) => {
            tracing::debug!("wacli: chat-title resolver task failed: {error}");
            None
        }
    }
}

/// Split a WhatsApp JID into its user part (device suffix removed) and server.
fn split_jid(jid: &str) -> Option<(&str, &str)> {
    let (user, server) = jid.split_once('@')?;
    let user = user.split_once(':').map_or(user, |(base, _)| base);
    (!user.is_empty() && !server.is_empty()).then_some((user, server))
}

/// Whether the wacli store exposes `table`. Every table this module reads apart
/// from `messages` is optional and version-dependent, so callers degrade
/// instead of failing when one is missing.
fn store_table_exists(conn: &rusqlite::Connection, table: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = ?1
         )",
        [table],
        |row| row.get::<_, bool>(0),
    )
    .with_context(|| format!("inspect wacli store schema for table {table}"))
}

/// Alternate chat JIDs for `chat_id` taken from whatsmeow's LID map.
///
/// wacli's webhook addresses one-to-one chats by LID (`<id>@lid`) while its own
/// metadata database stores the very same conversation under the phone-number
/// JID (`<number>@s.whatsapp.net`), so a media lookup keyed on the webhook's
/// JID never matches. The only offline mapping between the two forms lives in
/// the whatsmeow session store that sits beside `wacli.db`; it is optional and
/// its schema belongs to an external program, so every step degrades to "no
/// alias" rather than failing the lookup.
pub(super) fn lid_alias_chat_ids(store_root: &Path, chat_id: &str) -> Vec<String> {
    let Some((user, server)) = split_jid(chat_id) else {
        return Vec::new();
    };
    // Fixed statements per direction: the mapped column is a schema identifier
    // and can never be bound as a parameter, so it is never interpolated.
    let (query, alias_server) = match server {
        "lid" => (
            "SELECT pn FROM whatsmeow_lid_map WHERE lid = ?1 LIMIT 1",
            "s.whatsapp.net",
        ),
        "s.whatsapp.net" => ("SELECT lid FROM whatsmeow_lid_map WHERE pn = ?1 LIMIT 1", "lid"),
        _ => return Vec::new(),
    };

    let db_path = store_root.join(WACLI_SESSION_DB_FILE);
    if !db_path.is_file() {
        return Vec::new();
    }
    let mut conn = match rusqlite::Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => conn,
        Err(error) => {
            tracing::debug!("wacli: cannot open the whatsmeow session store read-only: {error}");
            return Vec::new();
        }
    };
    if let Err(error) = crate::runtime::sqlite_pool::install_busy_handler(&mut conn) {
        tracing::debug!("wacli: cannot install a busy handler on the whatsmeow session store: {error}");
        return Vec::new();
    }
    match store_table_exists(&conn, "whatsmeow_lid_map") {
        Ok(true) => {}
        Ok(false) => return Vec::new(),
        Err(error) => {
            tracing::debug!("wacli: cannot inspect the whatsmeow LID map schema: {error}");
            return Vec::new();
        }
    }

    let mapped = match conn.query_row(query, [user], |row| row.get::<_, String>(0)).optional() {
        Ok(mapped) => mapped,
        Err(error) => {
            tracing::debug!("wacli: whatsmeow LID map lookup failed: {error}");
            return Vec::new();
        }
    };
    let Some(mapped) = mapped else {
        return Vec::new();
    };

    // The column holds a bare number in current stores, but treat a fully
    // qualified JID as valid input too, and accept only digits so a malformed
    // external row can never be spliced into a JID.
    let mapped = mapped.trim();
    let mapped_user = mapped.split_once('@').map_or(mapped, |(user, _)| user);
    let mapped_user = mapped_user.split_once(':').map_or(mapped_user, |(base, _)| base);
    if mapped_user.is_empty() || !mapped_user.bytes().all(|byte| byte.is_ascii_digit()) {
        return Vec::new();
    }
    vec![format!("{mapped_user}@{alias_server}")]
}

/// Every chat JID under which the wacli store may hold `chat_id`'s messages,
/// most specific first.
pub(super) fn media_lookup_chat_ids<'a>(store_root: &Path, chat_id: &'a str) -> Vec<Cow<'a, str>> {
    let mut candidates: Vec<Cow<'a, str>> = vec![Cow::Borrowed(chat_id)];
    // A device-qualified JID (`<user>:<device>@server`) never matches the bare
    // chat row wacli writes, so try the bare form too.
    if let Some((user, server)) = split_jid(chat_id) {
        let bare = format!("{user}@{server}");
        if bare != chat_id {
            candidates.push(Cow::Owned(bare));
        }
    }
    for alias in lid_alias_chat_ids(store_root, chat_id) {
        if !candidates.iter().any(|candidate| candidate.as_ref() == alias) {
            candidates.push(Cow::Owned(alias));
        }
    }
    candidates
}

/// Resolve media by message id alone, used only when the store holds no row at
/// all for the addressed chat (i.e. the webhook and the store disagree about
/// the chat's JID form and no LID mapping was available).
///
/// A WhatsApp message id addresses one conversation, so this refuses to answer
/// as soon as more than one chat carries the id: a colliding id yields "not
/// found", never another conversation's media.
fn query_unique_message_media_path(
    conn: &rusqlite::Connection,
    message_id: &str,
    aliases_exist: bool,
) -> Result<Option<String>> {
    let chats_with_id: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT chat_jid) FROM messages WHERE msg_id = ?1",
            [message_id],
            |row| row.get(0),
        )
        .context("count wacli chats carrying a message id")?;
    if chats_with_id != 1 {
        return Ok(None);
    }

    let primary = conn
        .query_row(
            "SELECT local_path FROM messages
             WHERE msg_id = ?1 AND COALESCE(local_path, '') <> ''
             LIMIT 1",
            [message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .context("query wacli message local media path by message id")?;
    if primary.is_some() || !aliases_exist {
        return Ok(primary);
    }

    let alias_chats_with_id: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT chat_jid) FROM message_local_media_aliases WHERE msg_id = ?1",
            [message_id],
            |row| row.get(0),
        )
        .context("count wacli media alias chats carrying a message id")?;
    if alias_chats_with_id != 1 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT local_path FROM message_local_media_aliases
         WHERE msg_id = ?1 AND COALESCE(local_path, '') <> ''
         ORDER BY local_path
         LIMIT 1",
        [message_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .context("query wacli media alias path by message id")
}

fn query_local_media_path(
    conn: &rusqlite::Connection,
    chat_ids: &[Cow<'_, str>],
    message_id: &str,
) -> Result<Option<String>> {
    for chat_id in chat_ids {
        let primary = conn
            .query_row(
                "SELECT local_path FROM messages
                 WHERE chat_jid = ?1 AND msg_id = ?2 AND COALESCE(local_path, '') <> ''
                 LIMIT 1",
                rusqlite::params![chat_id.as_ref(), message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .context("query wacli message local media path")?;
        if primary.is_some() {
            return Ok(primary);
        }
    }

    // `message_local_media_aliases` was added in wacli schema migration 22.
    // Existing stores can legitimately predate that migration even when the
    // running CLI already supports media downloads. Do not let the optional
    // compatibility table make the stable `messages.local_path` lookup fail.
    let aliases_exist = store_table_exists(conn, "message_local_media_aliases")?;
    if aliases_exist {
        for chat_id in chat_ids {
            let aliased = conn
                .query_row(
                    "SELECT local_path FROM message_local_media_aliases
                     WHERE chat_jid = ?1 AND msg_id = ?2 AND COALESCE(local_path, '') <> ''
                     ORDER BY local_path
                     LIMIT 1",
                    rusqlite::params![chat_id.as_ref(), message_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .context("query wacli media alias path")?;
            if aliased.is_some() {
                return Ok(aliased);
            }
        }
    }

    // The store knows this message under one of the addressed JIDs, so an empty
    // `local_path` means "not downloaded yet", not "wrong JID form". Never
    // widen the search in that case.
    for chat_id in chat_ids {
        let known: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_jid = ?1 AND msg_id = ?2)",
                rusqlite::params![chat_id.as_ref(), message_id],
                |row| row.get(0),
            )
            .context("probe wacli message row for the addressed chat")?;
        if known {
            return Ok(None);
        }
    }

    query_unique_message_media_path(conn, message_id, aliases_exist)
}

pub(super) fn wait_for_local_media_path(
    store_dir: &str,
    chat_id: &str,
    message_id: &str,
    timeout: Duration,
) -> Result<Option<PathBuf>> {
    let store_root = Path::new(store_dir)
        .canonicalize()
        .with_context(|| format!("canonicalize wacli store directory: {store_dir}"))?;
    let db_path = store_root.join("wacli.db");
    let mut conn = rusqlite::Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open wacli metadata database read-only: {}", db_path.display()))?;
    // The wacli helper process writes this database while we read it. A lock it
    // holds means "come back in a moment", not "this media does not exist", so
    // the lookup waits for the lock (warning periodically) instead of the 100 ms
    // deadline it used to give up after.
    crate::runtime::sqlite_pool::install_busy_handler(&mut conn).context("install wacli media lookup busy handler")?;

    // wacli's webhook and its own database can address the same one-to-one chat
    // by different JID forms, so resolve the alternates once up front: the LID
    // map does not change while a single message is being downloaded.
    let chat_ids = media_lookup_chat_ids(&store_root, chat_id);

    let deadline = Instant::now() + timeout;
    loop {
        if let Some(raw_path) = query_local_media_path(&conn, &chat_ids, message_id)? {
            let candidate = PathBuf::from(raw_path.trim());
            let candidate = if candidate.is_absolute() {
                candidate
            } else {
                store_root.join(candidate)
            };
            match candidate.canonicalize() {
                Ok(resolved) => {
                    if !resolved.starts_with(&store_root) {
                        anyhow::bail!("wacli local media path is outside the configured store");
                    }
                    return Ok(Some(resolved));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // The DB update and filesystem visibility can briefly race.
                }
                Err(error) => {
                    return Err(error).context("resolve wacli local media path");
                }
            }
        }

        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(MEDIA_RESOLVE_POLL_INTERVAL);
    }
}

pub(super) fn is_image_media(media: &WacliMedia) -> bool {
    media.media_type.trim().eq_ignore_ascii_case("image")
        || crate::media::type_id::category_for_mime(&media.mime_type) == Some(MediaCategory::Image)
}

pub(super) async fn resolve_inbound_image_marker(
    msg: &WacliParsedMessage,
    cfg: &WacliChannelConfig,
    artifact_owner: Option<&Arc<MediaArtifactOwner>>,
    max_image_bytes: usize,
) -> Option<String> {
    let media = msg.media.as_ref().filter(|media| is_image_media(media))?;
    let store_dir = cfg
        .store_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let owner = artifact_owner?;
    let store_dir = store_dir.to_string();
    let chat_id = msg.chat.trim().to_string();
    let message_id = msg.id.trim().to_string();

    let source = match crate::runtime::blocking::spawn_blocking(move || {
        wait_for_local_media_path(&store_dir, &chat_id, &message_id, MEDIA_RESOLVE_TIMEOUT)
    })
    .await
    {
        Ok(Ok(Some(path))) => path,
        Ok(Ok(None)) => {
            tracing::warn!("wacli: inbound image was not downloaded before the media resolution timeout");
            return None;
        }
        Ok(Err(error)) => {
            tracing::warn!("wacli: failed to resolve inbound image from the read-only store: {error}");
            return None;
        }
        Err(error) => {
            tracing::warn!("wacli: inbound image resolver task failed: {error}");
            return None;
        }
    };

    // The wacli helper names every inbound JPEG `.jfif` and can omit `MimeType`
    // entirely, so the file's own bytes decide the type; the declared MIME and
    // the on-disk name are only hints.
    let hint = TypeHint::new()
        .with_mime(&media.mime_type)
        .with_optional_file_name(source.to_str());
    match owner.import_channel_file(&source, &hint, max_image_bytes).await {
        Ok(artifact) => {
            if artifact.category != MediaCategory::Image {
                tracing::warn!(
                    declared_mime = %media.mime_type,
                    detected = %artifact.category.as_str(),
                    extension = %artifact.extension,
                    "wacli: inbound attachment announced as an image is not image content, dropping the marker"
                );
                return None;
            }
            tracing::info!(
                size_bytes = artifact.size_bytes,
                extension = %artifact.extension,
                "wacli: admitted inbound image into workspace media store"
            );
            Some(format!("[IMAGE:{}]", artifact.path.display()))
        }
        Err(error) => {
            let reason = match error {
                crate::media::ArtifactError::TooLarge { .. } => "too_large",
                crate::media::ArtifactError::InvalidLocalFile(_) => "invalid_local_file",
                crate::media::ArtifactError::Io { .. } => "io",
                _ => "rejected",
            };
            tracing::warn!(reason, "wacli: inbound image admission rejected");
            None
        }
    }
}
