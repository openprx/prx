use super::TELEGRAM_MAX_MESSAGE_LENGTH;
use crate::channels::traits::OutboundAttachment;
use std::path::Path;

/// Split a message into chunks that respect Telegram's 4096 character limit.
/// Tries to split at word boundaries when possible, and handles continuation.
pub(super) fn split_message_for_telegram(message: &str) -> Vec<String> {
    if message.chars().count() <= TELEGRAM_MAX_MESSAGE_LENGTH {
        return vec![message.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = message;

    while !remaining.is_empty() {
        // Find the byte offset for the Nth character boundary.
        let hard_split = remaining
            .char_indices()
            .nth(TELEGRAM_MAX_MESSAGE_LENGTH)
            .map_or(remaining.len(), |(idx, _)| idx);

        let chunk_end = if hard_split == remaining.len() {
            hard_split
        } else {
            // Try to find a good break point (newline, then space)
            let search_area = &remaining[..hard_split];

            // Prefer splitting at newline
            search_area.rfind('\n').map_or_else(
                || search_area.rfind(' ').map_or(hard_split, |pos| pos + 1),
                |pos| {
                    if search_area[..pos].chars().count() >= TELEGRAM_MAX_MESSAGE_LENGTH / 2 {
                        pos + 1
                    } else {
                        // Try space as fallback
                        search_area.rfind(' ').unwrap_or(hard_split) + 1
                    }
                },
            )
        };

        chunks.push(remaining[..chunk_end].to_string());
        remaining = &remaining[chunk_end..];
    }

    chunks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TelegramAttachmentKind {
    Image,
    Document,
    Video,
    Audio,
    Voice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TelegramAttachment {
    pub(super) kind: TelegramAttachmentKind,
    pub(super) target: String,
}

impl TelegramAttachmentKind {
    /// Map a resolved media format onto the Bot API method that fits it.
    ///
    /// Telegram's `sendVoice` documents ".OGG file encoded with OPUS, or in
    /// .MP3 format, or in .M4A format", so OGG/Opus is routed to voice while the
    /// rest of the audio class stays on `sendAudio`.
    fn from_media_type(media_type: crate::media::type_id::MediaType) -> Option<Self> {
        match media_type.extension {
            "ogg" | "opus" => Some(Self::Voice),
            _ => Self::from_category(media_type.category),
        }
    }

    pub(super) const fn from_category(category: crate::media::MediaCategory) -> Option<Self> {
        use crate::media::MediaCategory;
        Some(match category {
            MediaCategory::Image => Self::Image,
            MediaCategory::Video => Self::Video,
            MediaCategory::Audio => Self::Audio,
            MediaCategory::Document | MediaCategory::Archive => Self::Document,
            MediaCategory::Other => return None,
        })
    }

    pub(super) const fn category(self) -> crate::media::MediaCategory {
        use crate::media::MediaCategory;
        match self {
            Self::Image => MediaCategory::Image,
            Self::Video => MediaCategory::Video,
            Self::Audio | Self::Voice => MediaCategory::Audio,
            Self::Document => MediaCategory::Document,
        }
    }

    /// Canonical marker spelling for this kind, for messages that must name the
    /// kind without echoing the target path.
    const fn marker_name(self) -> &'static str {
        match self {
            Self::Image => "IMAGE",
            Self::Document => "DOCUMENT",
            Self::Video => "VIDEO",
            Self::Audio => "AUDIO",
            Self::Voice => "VOICE",
        }
    }

    fn from_marker(marker: &str) -> Option<Self> {
        match marker.trim().to_ascii_uppercase().as_str() {
            "IMAGE" | "PHOTO" => Some(Self::Image),
            "DOCUMENT" | "FILE" => Some(Self::Document),
            "VIDEO" => Some(Self::Video),
            "AUDIO" => Some(Self::Audio),
            "VOICE" => Some(Self::Voice),
            _ => None,
        }
    }
}

pub(super) fn is_http_url(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// Number of leading bytes read to identify a local attachment's real type.
/// Every magic number the shared table knows lives well inside this window.
const ATTACHMENT_HEADER_BYTES: usize = 4096;

/// Read the leading bytes of a local attachment, or `None` when it cannot be read.
pub(super) async fn read_attachment_header(path: &Path) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "Telegram: cannot read attachment header");
            return None;
        }
    };
    let mut header = Vec::with_capacity(ATTACHMENT_HEADER_BYTES);
    match (&mut file)
        .take(ATTACHMENT_HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .await
    {
        Ok(_) => Some(header),
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "Telegram: cannot read attachment header");
            None
        }
    }
}

/// Infer the Bot API send method from a target's name alone.
///
/// Used for `https://` targets and for path-only messages before the file is
/// opened; local files are re-checked against their real content in
/// [`TelegramChannel::send_attachment`].
pub(super) fn infer_attachment_kind_from_target(target: &str) -> Option<TelegramAttachmentKind> {
    TelegramAttachmentKind::from_media_type(crate::media::type_id::from_file_name(target)?)
}

/// The path-or-URL token a message consists of, before anything is asked about
/// what it points at.
///
/// Split out of [`parse_path_only_attachment`] so the cross-channel gate can
/// reuse the exact same shape test without inheriting the existence check: the
/// gate must refuse a path that is absent when it runs and present when the
/// send runs.
fn path_only_attachment_candidate(message: &str) -> Option<&str> {
    let trimmed = message.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }

    let candidate = trimmed.trim_matches(|c| matches!(c, '`' | '"' | '\''));
    if candidate.chars().any(char::is_whitespace) {
        return None;
    }

    Some(candidate.strip_prefix("file://").unwrap_or(candidate))
}

pub(super) fn parse_path_only_attachment(message: &str) -> Option<TelegramAttachment> {
    let candidate = path_only_attachment_candidate(message)?;
    let kind = infer_attachment_kind_from_target(candidate)?;

    if !is_http_url(candidate) && !Path::new(candidate).exists() {
        return None;
    }

    Some(TelegramAttachment {
        kind,
        target: candidate.to_string(),
    })
}

/// Telegram's own answer to "would this text leave as a file upload?".
///
/// Retraces [`Channel::send`] step for step — the same tag stripping, the same
/// marker parser, the same path-only reading — so the answer cannot disagree
/// with what the send actually does. It is stricter in exactly one place: the
/// path-only branch does not require the file to exist, because between the
/// question and the send it might start to.
pub(super) fn parsed_outbound_attachment(message: &str) -> Option<OutboundAttachment> {
    let content = strip_tool_call_tags(message);
    if let Some(attachment) = parse_attachment_markers(&content).1.first() {
        return Some(OutboundAttachment::Marker(attachment.kind.marker_name()));
    }
    let candidate = path_only_attachment_candidate(&content)?;
    infer_attachment_kind_from_target(candidate).map(|_| OutboundAttachment::BarePath)
}

/// Strip tool_call XML-style tags from message text.
/// These tags are used internally but must not be sent to Telegram as raw markup,
/// since Telegram's Markdown parser will reject them (causing status 400 errors).
pub(super) fn strip_tool_call_tags(message: &str) -> String {
    const TOOL_CALL_OPEN_TAGS: [&str; 5] = ["<tool_call>", "<toolcall>", "<tool-call>", "<tool>", "<invoke>"];

    fn find_first_tag<'a>(haystack: &str, tags: &'a [&'a str]) -> Option<(usize, &'a str)> {
        tags.iter()
            .filter_map(|tag| haystack.find(tag).map(|idx| (idx, *tag)))
            .min_by_key(|(idx, _)| *idx)
    }

    fn matching_close_tag(open_tag: &str) -> Option<&'static str> {
        match open_tag {
            "<tool_call>" => Some("</tool_call>"),
            "<toolcall>" => Some("</toolcall>"),
            "<tool-call>" => Some("</tool-call>"),
            "<tool>" => Some("</tool>"),
            "<invoke>" => Some("</invoke>"),
            _ => None,
        }
    }

    fn extract_first_json_end(input: &str) -> Option<usize> {
        let trimmed = input.trim_start();
        let trim_offset = input.len().saturating_sub(trimmed.len());

        for (byte_idx, ch) in trimmed.char_indices() {
            if ch != '{' && ch != '[' {
                continue;
            }

            let slice = &trimmed[byte_idx..];
            let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<serde_json::Value>();
            if let Some(Ok(_value)) = stream.next() {
                let consumed = stream.byte_offset();
                if consumed > 0 {
                    return Some(trim_offset + byte_idx + consumed);
                }
            }
        }

        None
    }

    fn strip_leading_close_tags(mut input: &str) -> &str {
        loop {
            let trimmed = input.trim_start();
            if !trimmed.starts_with("</") {
                return trimmed;
            }

            let Some(close_end) = trimmed.find('>') else {
                return "";
            };
            input = &trimmed[close_end + 1..];
        }
    }

    let mut kept_segments = Vec::new();
    let mut remaining = message;

    while let Some((start, open_tag)) = find_first_tag(remaining, &TOOL_CALL_OPEN_TAGS) {
        let before = &remaining[..start];
        if !before.is_empty() {
            kept_segments.push(before.to_string());
        }

        let Some(close_tag) = matching_close_tag(open_tag) else {
            break;
        };
        let after_open = &remaining[start + open_tag.len()..];

        if let Some(close_idx) = after_open.find(close_tag) {
            remaining = &after_open[close_idx + close_tag.len()..];
            continue;
        }

        if let Some(consumed_end) = extract_first_json_end(after_open) {
            remaining = strip_leading_close_tags(&after_open[consumed_end..]);
            continue;
        }

        kept_segments.push(remaining[start..].to_string());
        remaining = "";
        break;
    }

    if !remaining.is_empty() {
        kept_segments.push(remaining.to_string());
    }

    let mut result = kept_segments.concat();

    // Clean up any resulting blank lines (but preserve paragraphs)
    while result.contains("\n\n\n") {
        result = result.replace("\n\n\n", "\n\n");
    }

    result.trim().to_string()
}

pub(super) fn parse_attachment_markers(message: &str) -> (String, Vec<TelegramAttachment>) {
    let mut cleaned = String::with_capacity(message.len());
    let mut attachments = Vec::new();
    let mut cursor = 0;

    while cursor < message.len() {
        let Some(open_rel) = message[cursor..].find('[') else {
            cleaned.push_str(&message[cursor..]);
            break;
        };

        let open = cursor + open_rel;
        cleaned.push_str(&message[cursor..open]);

        let Some(close_rel) = message[open..].find(']') else {
            cleaned.push_str(&message[open..]);
            break;
        };

        let close = open + close_rel;
        let marker = &message[open + 1..close];

        let parsed = marker.split_once(':').and_then(|(kind, target)| {
            let kind = TelegramAttachmentKind::from_marker(kind)?;
            let target = target.trim();
            if target.is_empty() {
                return None;
            }
            Some(TelegramAttachment {
                kind,
                target: target.to_string(),
            })
        });

        if let Some(attachment) = parsed {
            attachments.push(attachment);
        } else {
            cleaned.push_str(&message[open..=close]);
        }

        cursor = close + 1;
    }

    (cleaned.trim().to_string(), attachments)
}
