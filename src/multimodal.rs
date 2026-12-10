use crate::config::MultimodalConfig;
use crate::media::{ArtifactError, MediaArtifactOwner};
use crate::providers::ChatMessage;
use anyhow::Result as AnyResult;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::borrow::Cow;
use std::path::Path;

const IMAGE_TAG_OPEN: &str = "[IMAGE:";
const PERMITTED_IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"];

/// Bounded vision token budget per attached image (~4 high-detail 512x512 tiles
/// on OpenAI/Codex `85 + 4 * 170 = 765`), used by context budget and send
/// admission so inline `data:image/...;base64,...` markers are never tokenized
/// as tens or hundreds of thousands of BPE text tokens.
pub(crate) const ESTIMATED_TOKENS_PER_IMAGE: usize = 768;

/// Marker kinds that something downstream acts on: `[IMAGE:...]` is resolved
/// into a provider image payload by [`prepare_messages_for_provider`], the rest
/// are turned into channel attachments by
/// [`crate::channels::traits::extract_outgoing_media`].
const ACTIONABLE_MEDIA_MARKER_KINDS: &[&str] = &["IMAGE", "DOCUMENT", "AUDIO", "VOICE", "VIDEO"];

/// Suffix appended by every truncation helper in this module.
#[cfg(test)]
const TRUNCATION_ELLIPSIS: &str = "...";

mod contracts {
    use crate::providers::ChatMessage;
    use std::fmt;

    type Txt = std::string::String;
    type Sz = core::primitive::usize;
    type Flag = core::primitive::bool;

    /// Provider-ready chat history produced after resolving user `[IMAGE:...]` references.
    #[derive(Clone, Debug)]
    pub struct PreparedTurnBatch {
        /// Normalized message list with valid image markers rewritten to `data:` URIs.
        pub messages: std::vec::Vec<ChatMessage>,
        /// True when at least one live image payload remains attached.
        pub contains_images: Flag,
    }

    /// Validation and loading errors raised while preparing multimodal image attachments.
    #[derive(Debug)]
    pub enum MediaPrepFailure {
        TooManyImages { found: Sz, max_images: Sz },
        ImageTooLarge { size_bytes: Sz, max_bytes: Sz, input: Txt },
        UnsupportedMime { mime: Txt, input: Txt },
        RemoteFetchDisabled { input: Txt },
        ImageSourceNotFound { input: Txt },
        InvalidMarker { reason: Txt, input: Txt },
        SsrfBlocked { host: Txt, input: Txt },
        RemoteFetchFailed { reason: Txt, input: Txt },
        LocalReadFailed { reason: Txt, input: Txt },
        WorkspacePathDenied { input: Txt },
    }

    impl fmt::Display for MediaPrepFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::TooManyImages { found, max_images } => {
                    write!(
                        f,
                        "multimodal image limit exceeded: max_images={max_images}, found={found}"
                    )
                }
                Self::ImageTooLarge {
                    size_bytes,
                    max_bytes,
                    input,
                } => write!(
                    f,
                    "multimodal image size limit exceeded for '{input}': {size_bytes} bytes > {max_bytes} bytes"
                ),
                Self::UnsupportedMime { mime, input } => {
                    write!(f, "multimodal image MIME type is not allowed for '{input}': {mime}")
                }
                Self::RemoteFetchDisabled { input } => {
                    write!(f, "multimodal remote image fetch is disabled for '{input}'")
                }
                Self::ImageSourceNotFound { input } => {
                    write!(f, "multimodal image source not found or unreadable: '{input}'")
                }
                Self::InvalidMarker { reason, input } => {
                    write!(f, "invalid multimodal image marker '{input}': {reason}")
                }
                Self::SsrfBlocked { host, input } => {
                    write!(
                        f,
                        "SSRF blocked: image URL targets a private/local address '{input}' (host: {host})"
                    )
                }
                Self::RemoteFetchFailed { reason, input } => {
                    write!(f, "failed to download remote image '{input}': {reason}")
                }
                Self::LocalReadFailed { reason, input } => {
                    write!(f, "failed to read local image '{input}': {reason}")
                }
                Self::WorkspacePathDenied { input } => {
                    write!(f, "multimodal image path is outside the active workspace: '{input}'")
                }
            }
        }
    }

    impl std::error::Error for MediaPrepFailure {}
}

pub use contracts::{MediaPrepFailure as MultimodalError, PreparedTurnBatch as PreparedMessages};

/// Byte offsets of one `[KIND:payload]` media marker inside a string.
#[derive(Debug, Clone, Copy)]
struct MediaMarkerSpan {
    /// Offset of the opening `[`.
    start: usize,
    /// Offset just past the closing `]`.
    end: usize,
    /// Range of the marker kind (`IMAGE`, `VOICE`, ...).
    kind_start: usize,
    kind_end: usize,
    /// Range of the payload between `:` and `]`.
    payload_start: usize,
    payload_end: usize,
}

/// Find the first complete actionable media marker at or after `from`.
///
/// Only complete markers are reported: an unterminated `[IMAGE:` is prose as
/// far as every caller here is concerned.
fn find_media_marker(content: &str, from: usize) -> Option<MediaMarkerSpan> {
    let mut cursor = from;
    loop {
        let rest = content.get(cursor..)?;
        let rel = rest.find('[')?;
        let start = cursor + rel;
        let after_bracket = start + 1;
        let tail = content.get(after_bracket..)?;
        let matched = ACTIONABLE_MEDIA_MARKER_KINDS
            .iter()
            .find(|kind| tail.starts_with(**kind) && tail.as_bytes().get(kind.len()) == Some(&b':'));
        if let Some(kind) = matched {
            let payload_start = after_bracket + kind.len() + 1;
            if let Some(rel_end) = content.get(payload_start..).and_then(|payload| payload.find(']')) {
                let payload_end = payload_start + rel_end;
                return Some(MediaMarkerSpan {
                    start,
                    end: payload_end + 1,
                    kind_start: after_bracket,
                    kind_end: after_bracket + kind.len(),
                    payload_start,
                    payload_end,
                });
            }
        }
        cursor = after_bracket;
    }
}

/// Rewrite actionable media markers into an inert, human-readable form.
pub fn neutralize_media_markers(content: &str) -> Cow<'_, str> {
    make_media_markers_inert(content)
}

/// Every marker kind that some parser in the tree acts on.
const INERT_MARKER_KINDS: &[&str] = &[
    "IMAGE",
    "PHOTO",
    "PICTURE",
    "DOCUMENT",
    "FILE",
    "ATTACHMENT",
    "AUDIO",
    "VOICE",
    "VIDEO",
    "GIF",
    "STICKER",
];

/// What [`make_media_markers_inert`] inserts after the `[` of a marker opener.
const INERT_MARKER_BREAK: char = '\u{200b}';

/// Whether the text right after a `[` opens a media marker in any parser's reading.
fn opens_media_marker(after_bracket: &str) -> bool {
    let rest = after_bracket.trim_start();
    let kind_len = rest.find(|ch: char| !ch.is_ascii_alphabetic()).unwrap_or(rest.len());
    let (Some(kind), Some(tail)) = (rest.get(..kind_len), rest.get(kind_len..)) else {
        return false;
    };
    !kind.is_empty()
        && INERT_MARKER_KINDS.iter().any(|known| kind.eq_ignore_ascii_case(known))
        && tail.trim_start().starts_with(':')
}

/// Rewrite caller-supplied text so no media marker in it is ever resolved.
pub fn make_media_markers_inert(text: &str) -> Cow<'_, str> {
    let mut inert = None::<String>;
    let mut copied_through = 0usize;
    for (open, _) in text.match_indices('[') {
        let after_bracket = open + 1;
        if !text.get(after_bracket..).is_some_and(opens_media_marker) {
            continue;
        }
        let output = inert.get_or_insert_with(|| String::with_capacity(text.len().saturating_add(16)));
        output.push_str(text.get(copied_through..after_bracket).unwrap_or_default());
        output.push(INERT_MARKER_BREAK);
        copied_through = after_bracket;
    }
    inert.map_or(Cow::Borrowed(text), |mut output| {
        output.push_str(text.get(copied_through..).unwrap_or_default());
        Cow::Owned(output)
    })
}

/// Keep live image attachments visible to routing without putting their
/// path, URL, or base64 payload into the decision request.
pub fn project_image_markers_for_routing(content: &str) -> Cow<'_, str> {
    let mut search_from = 0usize;
    let mut copied_through = 0usize;
    let mut projected = None::<String>;

    while let Some(span) = find_media_marker(content, search_from) {
        search_from = span.end;
        let kind = content.get(span.kind_start..span.kind_end).unwrap_or_default();
        let payload = content
            .get(span.payload_start..span.payload_end)
            .unwrap_or_default()
            .trim();
        if kind != "IMAGE" || payload.is_empty() || is_placeholder_reference(payload) {
            continue;
        }

        let output = projected.get_or_insert_with(|| String::with_capacity(content.len().min(4096)));
        output.push_str(content.get(copied_through..span.start).unwrap_or_default());
        output.push_str("(IMAGE attachment)");
        copied_through = span.end;
    }

    projected.map_or(Cow::Borrowed(content), |mut output| {
        output.push_str(content.get(copied_through..).unwrap_or_default());
        Cow::Owned(output)
    })
}

/// Pull a byte cut offset back to the opening `[` if it lands inside a
/// complete actionable media marker, so truncation never leaves a half-sliced
/// `[IMAGE:...` fragment.
pub(crate) fn pull_back_before_straddled_media_marker(content: &str, cut: usize) -> usize {
    let mut scan = 0usize;
    while let Some(span) = find_media_marker(content, scan) {
        if span.start >= cut {
            break;
        }
        if span.end > cut {
            return span.start;
        }
        scan = span.end;
    }
    cut
}

/// Truncate to `max_chars` characters without ever emitting half a marker.
#[cfg(test)]
fn truncate_preserving_media_markers(content: &str, max_chars: usize) -> Cow<'_, str> {
    let Some((char_cut, _)) = content.char_indices().nth(max_chars) else {
        return Cow::Borrowed(content);
    };

    let cut = pull_back_before_straddled_media_marker(content, char_cut);

    let mut out = String::with_capacity(cut + TRUNCATION_ELLIPSIS.len());
    out.push_str(content.get(..cut).unwrap_or_default().trim_end());
    out.push_str(TRUNCATION_ELLIPSIS);

    let mut budget = max_chars;
    let mut scan = cut;
    while let Some(span) = find_media_marker(content, scan) {
        scan = span.end;
        let marker = content.get(span.start..span.end).unwrap_or_default();
        let marker_chars = marker.chars().count();
        if marker_chars > budget {
            continue;
        }
        budget -= marker_chars;
        out.push('\n');
        out.push_str(marker);
    }

    Cow::Owned(out)
}

/// Whether a marker payload is a truncation fossil rather than a reference.
fn is_placeholder_reference(candidate: &str) -> bool {
    !candidate.is_empty() && candidate.chars().all(|ch| ch == '.' || ch == '\u{2026}')
}

impl MultimodalError {
    /// Whether the failure means "this one reference is unusable" rather than
    /// "the request crosses a limit or a security boundary".
    const fn is_unusable_reference(&self) -> bool {
        matches!(
            self,
            Self::ImageSourceNotFound { .. } | Self::LocalReadFailed { .. } | Self::InvalidMarker { .. }
        )
    }
}

/// Split `[IMAGE:...]` tags out of `text`, returning `(prose_without_tags, image_sources)`.
#[must_use]
pub fn parse_image_markers(text: &str) -> (String, Vec<String>) {
    let mut sources = Vec::new();
    let mut prose = String::with_capacity(text.len());
    let mut offset = 0usize;

    while offset < text.len() {
        let tail = text.get(offset..).unwrap_or_default();
        let Some(rel_open) = tail.find(IMAGE_TAG_OPEN) else {
            prose.push_str(tail);
            return (prose.trim().to_owned(), sources);
        };
        if rel_open > 0 {
            prose.push_str(tail.get(..rel_open).unwrap_or_default());
        }

        let tag_open = offset + rel_open;
        let inner_start = tag_open + IMAGE_TAG_OPEN.len();
        let closed = text
            .get(inner_start..)
            .and_then(|after_open| after_open.find(']').map(|rel| inner_start + rel));

        if let Some(tag_close) = closed {
            let raw_target = text.get(inner_start..tag_close).unwrap_or_default().trim();
            if raw_target.is_empty() || is_placeholder_reference(raw_target) {
                prose.push_str(text.get(tag_open..=tag_close).unwrap_or_default());
            } else {
                sources.push(raw_target.to_owned());
            }
            offset = tag_close + 1;
        } else {
            prose.push_str(text.get(tag_open..).unwrap_or_default());
            offset = text.len();
        }
        if offset >= text.len() {
            return (prose.trim().to_owned(), sources);
        }
    }

    (prose.trim().to_owned(), sources)
}

/// Count total actionable `[IMAGE:...]` references across all `"user"` role turns.
#[must_use]
pub fn count_image_markers(history: &[ChatMessage]) -> usize {
    let mut total = 0usize;
    for turn in history {
        if turn.role == "user" {
            total = total.saturating_add(parse_image_markers(&turn.content).1.len());
        }
    }
    total
}

/// Extract raw base64 payload bytes for Ollama's `images` field from either a `data:` URI or bare string.
#[must_use]
pub fn extract_ollama_image_payload(raw_marker: &str) -> Option<String> {
    let candidate = if raw_marker.starts_with("data:") {
        let (_, encoded) = raw_marker.split_once(',')?;
        encoded.trim()
    } else {
        raw_marker.trim()
    };
    (!candidate.is_empty()).then(|| candidate.to_owned())
}

/// Resolve user `[IMAGE:...]` references into validated `data:<mime>;base64,...` markers.
#[allow(clippy::manual_async_fn)]
pub fn prepare_messages_for_provider<'a>(
    history: &'a [ChatMessage],
    policy: &'a MultimodalConfig,
    store: &'a MediaArtifactOwner,
) -> impl std::future::Future<Output = AnyResult<PreparedMessages>> + Send + 'a {
    async move {
        let total_markers = count_image_markers(history);
        if let Some(limit) = policy.max_images
            && total_markers > limit
        {
            anyhow::bail!(MultimodalError::TooManyImages {
                found: total_markers,
                max_images: limit,
            });
        }

        if total_markers == 0 {
            let untouched = PreparedMessages {
                messages: history.to_vec(),
                contains_images: total_markers > 0,
            };
            return Ok(untouched);
        }

        let byte_ceiling = policy.max_image_bytes();
        let mut out_turns = Vec::with_capacity(history.len());
        let mut attached_count = 0usize;

        for turn in history {
            if turn.role != "user" {
                out_turns.push(turn.clone());
            } else {
                let (clean_prose, targets) = parse_image_markers(&turn.content);
                if targets.is_empty() {
                    out_turns.push(turn.clone());
                } else {
                    let mut encoded_uris = Vec::with_capacity(targets.len());
                    for target in targets {
                        let outcome = load_as_data_uri(&target, policy.allow_remote_fetch, byte_ceiling, store).await;
                        match outcome {
                            Ok(uri) => encoded_uris.push(uri),
                            Err(err) if err.is_unusable_reference() => {
                                tracing::warn!(
                                    image_ref = %target,
                                    error = %err,
                                    "multimodal: dropping unusable image reference and continuing without it"
                                );
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }

                    attached_count = attached_count.saturating_add(encoded_uris.len());
                    out_turns.push(ChatMessage {
                        role: turn.role.clone(),
                        content: rebuild_user_turn_content(&clean_prose, &encoded_uris),
                    });
                }
            }
        }

        let batch = PreparedMessages {
            messages: out_turns,
            contains_images: attached_count > 0,
        };
        Ok(batch)
    }
}

fn rebuild_user_turn_content(prose: &str, uris: &[String]) -> String {
    let mut buf = String::new();
    let body = prose.trim();
    if !body.is_empty() {
        buf.push_str(body);
        if !uris.is_empty() {
            buf.push_str("\n\n");
        }
    }
    for (idx, uri) in uris.iter().enumerate() {
        if idx > 0 {
            buf.push('\n');
        }
        buf.push_str(IMAGE_TAG_OPEN);
        buf.push_str(uri);
        buf.push(']');
    }
    buf
}

async fn load_as_data_uri(
    target: &str,
    remote_enabled: bool,
    byte_ceiling: usize,
    store: &MediaArtifactOwner,
) -> Result<String, MultimodalError> {
    let load_res = store.load(target, byte_ceiling, remote_enabled).await;
    let artifact = load_res.map_err(|err| convert_artifact_error(target, err))?;

    let detected_mime = infer_image_mime(
        artifact.path_hint.as_deref(),
        &artifact.bytes,
        artifact.content_type_hint.as_deref(),
    )
    .unwrap_or_else(|| "unknown".to_owned());

    if !PERMITTED_IMAGE_MIMES.contains(&detected_mime.as_str()) {
        return Err(MultimodalError::UnsupportedMime {
            mime: detected_mime,
            input: target.to_owned(),
        });
    }

    let b64 = STANDARD.encode(&artifact.bytes);
    Ok(format!("data:{detected_mime};base64,{b64}"))
}

fn convert_artifact_error(target: &str, err: ArtifactError) -> MultimodalError {
    let input = target.to_owned();
    match err {
        ArtifactError::TooLarge {
            actual_bytes,
            max_bytes,
            ..
        } => MultimodalError::ImageTooLarge {
            size_bytes: usize::try_from(actual_bytes).unwrap_or(usize::MAX),
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            input,
        },
        ArtifactError::RemoteDisabled(_) => MultimodalError::RemoteFetchDisabled { input },
        ArtifactError::SsrfBlocked { host, .. } => MultimodalError::SsrfBlocked { host, input },
        ArtifactError::OutsideWorkspace(_) => MultimodalError::WorkspacePathDenied { input },
        ArtifactError::InvalidLocalFile(_) => MultimodalError::ImageSourceNotFound { input },
        ArtifactError::InvalidDataUri(reason) => MultimodalError::InvalidMarker { reason, input },
        ArtifactError::Io { reason, .. } => MultimodalError::LocalReadFailed { reason, input },
        other => MultimodalError::RemoteFetchFailed {
            reason: other.to_string(),
            input,
        },
    }
}

fn infer_image_mime(path_hint: Option<&Path>, payload: &[u8], content_type: Option<&str>) -> Option<String> {
    if let Some(sig_mime) = sniff_magic_signature(payload) {
        return Some(sig_mime.to_owned());
    }
    if let Some(ext_mime) = path_hint
        .and_then(Path::extension)
        .and_then(|os| os.to_str())
        .and_then(mime_for_file_ext)
    {
        return Some(ext_mime.to_owned());
    }
    content_type.and_then(bare_mime_essence)
}

fn bare_mime_essence(raw_header: &str) -> Option<String> {
    let essence = raw_header.split(';').next()?.trim().to_ascii_lowercase();
    (!essence.is_empty()).then_some(essence)
}

const fn mime_for_file_ext(ext: &str) -> Option<&'static str> {
    if ext.eq_ignore_ascii_case("png") {
        Some("image/png")
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some("image/jpeg")
    } else if ext.eq_ignore_ascii_case("webp") {
        Some("image/webp")
    } else if ext.eq_ignore_ascii_case("gif") {
        Some("image/gif")
    } else if ext.eq_ignore_ascii_case("bmp") {
        Some("image/bmp")
    } else {
        None
    }
}

fn sniff_magic_signature(buf: &[u8]) -> Option<&'static str> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if buf.starts_with(PNG_SIG) {
        Some("image/png")
    } else if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if buf.starts_with(b"GIF87a") || buf.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if buf.starts_with(b"RIFF") && buf.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if buf.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

#[cfg(test)] // unit-test module
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    const MINIMAL_PNG_HEADER: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

    #[cfg_attr(test, test)]
    fn parse_image_markers_splits_multiple_tags_and_preserves_empty_tag() {
        let sample = "Inspect [IMAGE:/workspace/first.png] plus [IMAGE:https://example.com/second.jpg]";
        let (prose, sources) = parse_image_markers(sample);
        assert_eq!(prose, "Inspect  plus", "surrounding prose must remain");
        assert_eq!(
            sources,
            vec![
                "/workspace/first.png".to_owned(),
                "https://example.com/second.jpg".to_owned()
            ],
            "both image sources must be extracted in order"
        );

        let (empty_prose, empty_sources) = parse_image_markers("prefix [IMAGE:] suffix");
        assert_eq!(empty_prose, "prefix [IMAGE:] suffix", "empty tag stays literal");
        assert!(empty_sources.is_empty(), "empty tag yields no source");
    }

    #[cfg_attr(test, test)]
    fn infer_image_mime_follows_magic_then_extension_then_header_precedence() {
        let jpeg_header = [0xFF, 0xD8, 0xFF, 0xE0];
        let disguised = Path::new("capture.png");
        assert_eq!(
            infer_image_mime(Some(disguised), &jpeg_header, Some("image/gif")).as_deref(),
            Some("image/jpeg"),
            "binary magic signature must override mismatched extension and header"
        );

        let opaque = [0x00, 0x01, 0x02, 0x03];
        assert_eq!(
            infer_image_mime(Some(Path::new("diagram.webp")), &opaque, None).as_deref(),
            Some("image/webp"),
            "file extension must be used when magic bytes are unknown"
        );
        assert_eq!(
            infer_image_mime(None, &opaque, Some("Image/GIF; charset=binary")).as_deref(),
            Some("image/gif"),
            "Content-Type header essence must be used as final fallback"
        );
    }

    #[cfg_attr(test, tokio::test)]
    async fn prepare_messages_encodes_workspace_image_and_enforces_limits() {
        let ws = tempfile::tempdir().expect("test: temp workspace");
        let img_file = ws.path().join("frame.png");
        std::fs::write(&img_file, MINIMAL_PNG_HEADER).expect("test: write png header");

        let owner = MediaArtifactOwner::for_workspace(ws.path());
        let turns = vec![ChatMessage::user(format!(
            "Review capture [IMAGE:{}]",
            img_file.display()
        ))];

        let default_policy = MultimodalConfig::default();
        let ok_fut = prepare_messages_for_provider(&turns, &default_policy, owner.as_ref());
        let outcome = ok_fut.await.expect("test: valid workspace PNG");
        assert!(outcome.contains_images, "resolved PNG must set contains_images");
        let (body, uris) = parse_image_markers(&outcome.messages[0].content);
        assert_eq!(body, "Review capture", "prose must survive normalization");
        assert_eq!(uris.len(), 1, "one data URI expected");
        assert!(
            uris[0].starts_with("data:image/png;base64,"),
            "must encode PNG data URI"
        );

        // Count overflow rejection
        let two_imgs = vec![ChatMessage::user(format!(
            "[IMAGE:{0}]\n[IMAGE:{0}]",
            img_file.display()
        ))];
        let mut count_cap = MultimodalConfig::default();
        count_cap.max_images = Some(1);
        count_cap.max_image_size_mb = Some(4);
        count_cap.allow_remote_fetch = false;
        let count_res = prepare_messages_for_provider(&two_imgs, &count_cap, owner.as_ref()).await;
        let count_err = count_res.expect_err("test: image count cap must reject");
        assert!(
            count_err.to_string().contains("multimodal image limit exceeded"),
            "unexpected count error: {count_err}"
        );

        // Remote disabled rejection
        let remote_turns = vec![ChatMessage::user("See [IMAGE:https://example.com/a.png]".to_owned())];
        let remote_res = prepare_messages_for_provider(&remote_turns, &count_cap, owner.as_ref()).await;
        let remote_err = remote_res.expect_err("test: disabled remote fetch must reject");
        assert!(
            remote_err
                .to_string()
                .contains("multimodal remote image fetch is disabled"),
            "unexpected remote error: {remote_err}"
        );

        // Size limit rejection
        let huge_file = ws.path().join("oversized.png");
        std::fs::write(&huge_file, vec![0_u8; 1024 * 1024 + 8]).expect("test: write oversized file");
        let mut size_cap = MultimodalConfig::default();
        size_cap.max_images = Some(4);
        size_cap.max_image_size_mb = Some(1);
        size_cap.allow_remote_fetch = false;
        let size_turns = vec![ChatMessage::user(format!("[IMAGE:{}]", huge_file.display()))];
        let size_res = prepare_messages_for_provider(&size_turns, &size_cap, owner.as_ref()).await;
        let size_err = size_res.expect_err("test: oversized image must reject");
        assert!(
            size_err.to_string().contains("multimodal image size limit exceeded"),
            "unexpected size error: {size_err}"
        );
    }

    #[cfg_attr(test, test)]
    fn extract_ollama_image_payload_strips_data_uri_prefix() {
        assert_eq!(
            extract_ollama_image_payload("data:image/webp;base64,QUJDRA==").as_deref(),
            Some("QUJDRA=="),
            "base64 body after comma must be returned"
        );
        assert_eq!(
            extract_ollama_image_payload("data:image/png;base64,   "),
            None,
            "empty data URI body must yield None"
        );
    }

    #[test]
    fn parse_image_markers_ignores_ellipsis_placeholder() {
        let quoted = "Media markers (`[IMAGE:...]` etc.) are not mapped to sends";
        let (cleaned, refs) = parse_image_markers(quoted);

        assert!(refs.is_empty(), "an ellipsis fossil is not an image reference");
        assert_eq!(cleaned, quoted, "the surrounding prose must survive untouched");
    }

    #[test]
    fn parse_image_markers_ignores_unicode_ellipsis_placeholder() {
        let (_, refs) = parse_image_markers("see [IMAGE:\u{2026}] here");
        assert!(refs.is_empty(), "expected an empty value");
    }

    #[test]
    fn parse_image_markers_still_accepts_a_dotted_relative_path() {
        let (_, refs) = parse_image_markers("[IMAGE:../shots/a.png]");
        assert_eq!(refs, vec!["../shots/a.png".to_string()]);
    }

    #[test]
    fn neutralize_media_markers_borrows_when_there_is_nothing_to_do() {
        let content = "plain text with [brackets] but no markers";
        assert!(matches!(neutralize_media_markers(content), Cow::Borrowed(_)));
    }

    #[test]
    fn neutralize_media_markers_defangs_every_actionable_kind() {
        let quoted = "a [IMAGE:/tmp/a.png] b [VOICE:/tmp/b.m4a] c [DOCUMENT:/tmp/c.pdf] \
                      d [VIDEO:/tmp/d.mp4] e [AUDIO:/tmp/e.ogg] f";
        let out = neutralize_media_markers(quoted);

        for kind in ["IMAGE", "VOICE", "DOCUMENT", "VIDEO", "AUDIO"] {
            assert!(
                !out.contains(&format!("[{kind}:")),
                "quoted {kind} marker must lose its trigger, got: {out}"
            );
            assert!(
                out.contains(&format!("[{INERT_MARKER_BREAK}{kind}:")),
                "payload must stay readable behind the inert break: {out}"
            );
        }
        assert!(out.contains("/tmp/a.png") && out.contains("/tmp/e.ogg"));
        assert!(
            crate::channels::traits::extract_outgoing_media(&out)
                .expect("test: media extraction")
                .1
                .is_empty(),
            "expected an empty value"
        );
        assert!(parse_image_markers(&out).1.is_empty(), "expected an empty value");
    }

    #[test]
    fn neutralize_media_markers_breaks_an_unterminated_opener() {
        let content = "truncated tail [IMAGE:/tmp/half";
        assert_eq!(
            neutralize_media_markers(content),
            "truncated tail [\u{200b}IMAGE:/tmp/half"
        );
    }

    #[test]
    fn routing_projection_bounds_live_image_payload_without_changing_other_media() {
        let content = format!(
            "Analyze [IMAGE:data:image/png;base64,{}] and keep [DOCUMENT:/tmp/report.pdf]",
            "A".repeat(1024 * 1024)
        );

        let projected = project_image_markers_for_routing(&content);

        assert_eq!(
            projected,
            "Analyze (IMAGE attachment) and keep [DOCUMENT:/tmp/report.pdf]"
        );
        assert!(projected.len() < 100, "routing projection must not retain image bytes");
    }

    #[test]
    fn truncate_preserving_media_markers_returns_short_input_unchanged() {
        assert!(matches!(
            truncate_preserving_media_markers("short", 64),
            Cow::Borrowed("short")
        ));
    }

    #[test]
    fn truncate_preserving_media_markers_never_slices_a_marker() {
        let content = format!("{}[IMAGE:/tmp/very/long/path/photo.png] tail", "x".repeat(20));
        let out = truncate_preserving_media_markers(&content, 40);

        assert!(
            !out.contains("[IMAGE:/tmp/very/long/path/ph..."),
            "a half marker must never be emitted: {out}"
        );
        assert!(
            out.contains("[IMAGE:/tmp/very/long/path/photo.png]"),
            "the whole marker must be preserved: {out}"
        );
        let (_, refs) = parse_image_markers(&out);
        assert_eq!(refs, vec!["/tmp/very/long/path/photo.png".to_string()]);
    }

    #[test]
    fn truncate_preserving_media_markers_drops_an_oversized_marker_whole() {
        let content = format!("{}[IMAGE:/tmp/very/long/path/photo.png] tail", "x".repeat(20));
        let out = truncate_preserving_media_markers(&content, 30);

        assert!(!out.contains("[IMAGE:"), "no marker fragment may survive: {out}");
        assert!(parse_image_markers(&out).1.is_empty(), "expected an empty value");
    }

    #[test]
    fn truncate_preserving_media_markers_keeps_markers_past_the_cut() {
        let content = format!("{}[IMAGE:/tmp/a.png]", "y".repeat(200));
        let out = truncate_preserving_media_markers(&content, 50);

        assert!(out.starts_with(&"y".repeat(50)));
        assert!(out.contains("..."));
        assert_eq!(parse_image_markers(&out).1, vec!["/tmp/a.png".to_string()]);
    }

    #[tokio::test]
    async fn prepare_messages_drops_a_dead_reference_and_keeps_the_text() {
        let ws = tempfile::tempdir().expect("test: temp workspace");
        let missing = ws.path().join("deleted-artifact.png");
        let turns = vec![ChatMessage::user(format!(
            "what is this [IMAGE:{}] please",
            missing.display()
        ))];
        let owner = MediaArtifactOwner::for_workspace(ws.path());

        let prepared = prepare_messages_for_provider(&turns, &MultimodalConfig::default(), owner.as_ref())
            .await
            .expect("a dead reference must not fail the turn");

        assert!(!prepared.contains_images);
        let body = &prepared.messages[0].content;
        assert!(
            body.contains("what is this") && body.contains("please"),
            "text must survive: {body}"
        );
        assert!(
            !body.contains("[IMAGE:"),
            "the dead reference must be dropped, not forwarded: {body}"
        );
    }

    #[tokio::test]
    async fn prepare_messages_keeps_live_images_when_a_sibling_reference_is_dead() {
        let ws = tempfile::tempdir().expect("test: temp workspace");
        let live_png = ws.path().join("good.png");
        std::fs::write(&live_png, MINIMAL_PNG_HEADER).expect("test: write live png");
        let gone_png = ws.path().join("gone.png");

        let turns = vec![ChatMessage::user(format!(
            "compare [IMAGE:{}] with [IMAGE:{}]",
            live_png.display(),
            gone_png.display()
        ))];
        let owner = MediaArtifactOwner::for_workspace(ws.path());

        let batch = prepare_messages_for_provider(&turns, &MultimodalConfig::default(), owner.as_ref())
            .await
            .expect("one dead sibling must not fail the turn");

        assert!(batch.contains_images, "live sibling image must remain attached");
        let extracted = parse_image_markers(&batch.messages[0].content).1;
        assert_eq!(extracted.len(), 1, "only live image must remain");
        assert!(extracted[0].starts_with("data:image/png;base64,"));
    }

    #[tokio::test]
    async fn prepare_messages_rejects_workspace_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), MINIMAL_PNG_HEADER).unwrap();
        let messages = vec![ChatMessage::user(format!("[IMAGE:{}]", outside.path().display()))];
        let artifacts = MediaArtifactOwner::for_workspace(workspace.path());

        let error = prepare_messages_for_provider(&messages, &MultimodalConfig::default(), artifacts.as_ref())
            .await
            .expect_err("outside-workspace image must be rejected");

        assert!(error.to_string().contains("outside the active workspace"));
    }

    #[test]
    fn context_token_accounting_bounds_large_base64_image_data_uri_markers() {
        let synthetic_b64 = STANDARD.encode(vec![0x5a_u8; 192 * 1024]);
        let path_msg = vec![ChatMessage::user(
            "[Image #1 clipboard 1718x256] [IMAGE:/state/chat-attachments/run/shot.png] Read bottom bar",
        )];
        let (cleaned_text, _) = parse_image_markers(&path_msg[0].content);
        let data_uri_msg = vec![ChatMessage::user(rebuild_user_turn_content(
            &cleaned_text,
            &[format!("data:image/png;base64,{synthetic_b64}")],
        ))];

        let path_tokens = crate::context::budget::estimate_history_tokens_with_source(&path_msg).tokens;
        let data_uri_tokens = crate::context::budget::estimate_history_tokens_with_source(&data_uri_msg).tokens;

        assert_eq!(
            path_tokens, data_uri_tokens,
            "pre-multimodal path marker and post-multimodal base64 data URI must budget identically"
        );
        assert!(
            (ESTIMATED_TOKENS_PER_IMAGE..ESTIMATED_TOKENS_PER_IMAGE + 64).contains(&data_uri_tokens),
            "image token estimate must stay bounded (~768 + short prose), got {data_uri_tokens}"
        );
    }

    #[test]
    fn pull_back_before_straddled_media_marker_never_slices_an_image_marker() {
        let prefix = "x".repeat(120);
        let marker = "[IMAGE:/state/chat-attachments/run/abc-clipboard.png]";
        let full = format!("{prefix}{marker} trailing");
        let mid_marker_cut = prefix.len() + 15;
        let safe_cut = pull_back_before_straddled_media_marker(&full, mid_marker_cut);
        assert_eq!(safe_cut, prefix.len());
        assert!(!full[..safe_cut].contains("[IMAGE:"));
    }
}
