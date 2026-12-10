//! Outbound text chunking, fabricated tool-XML removal, and attachment marker parsing for Telegram.

use crate::channels::traits::OutboundAttachment;
use crate::media::{MediaCategory, TypeHint, type_id};
use std::path::Path;
use tokio::io::AsyncReadExt;

/// Maximum text length accepted by Telegram's `sendMessage` and `editMessageText` APIs.
pub(super) const TELEGRAM_CHAR_LIMIT: usize = 4096;
const MAGIC_PROBE_WINDOW_BYTES: usize = 4096;

const TOOL_XML_OPENERS: [(&str, &str); 5] = [
    ("<tool_call>", "</tool_call>"),
    ("<toolcall>", "</toolcall>"),
    ("<tool-call>", "</tool-call>"),
    ("<tool>", "</tool>"),
    ("<invoke>", "</invoke>"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TelegramMediaKind {
    Photo,
    Document,
    Video,
    Audio,
    Voice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OutboundMediaItem {
    pub(super) kind: TelegramMediaKind,
    pub(super) location: String,
}

impl TelegramMediaKind {
    pub(super) fn from_marker_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_uppercase().as_str() {
            "IMAGE" | "PHOTO" => Some(Self::Photo),
            "DOCUMENT" | "FILE" => Some(Self::Document),
            "VIDEO" => Some(Self::Video),
            "AUDIO" => Some(Self::Audio),
            "VOICE" => Some(Self::Voice),
            _ => None,
        }
    }

    pub(super) const fn canonical_gate_label(self) -> &'static str {
        match self {
            Self::Photo => "IMAGE",
            Self::Document => "DOCUMENT",
            Self::Video => "VIDEO",
            Self::Audio => "AUDIO",
            Self::Voice => "VOICE",
        }
    }

    pub(super) const fn from_media_category(category: MediaCategory) -> Option<Self> {
        match category {
            MediaCategory::Image => Some(Self::Photo),
            MediaCategory::Video => Some(Self::Video),
            MediaCategory::Audio => Some(Self::Audio),
            MediaCategory::Document | MediaCategory::Archive => Some(Self::Document),
            MediaCategory::Other => None,
        }
    }

    pub(super) const fn media_category(self) -> MediaCategory {
        match self {
            Self::Photo => MediaCategory::Image,
            Self::Video => MediaCategory::Video,
            Self::Audio | Self::Voice => MediaCategory::Audio,
            Self::Document => MediaCategory::Document,
        }
    }

    fn from_resolved_type(resolved: type_id::MediaType) -> Option<Self> {
        match resolved.extension {
            "ogg" | "oga" | "opus" => Some(Self::Voice),
            _ => Self::from_media_category(resolved.category),
        }
    }
}

pub(super) fn is_remote_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

/// Infer [`TelegramMediaKind`] purely from the filename or URL extension table.
pub(super) fn media_kind_from_name(target: &str) -> Option<TelegramMediaKind> {
    type_id::from_file_name(target).and_then(TelegramMediaKind::from_resolved_type)
}

/// Inspect the leading magic bytes of `path` so mislabeled local files (e.g. an MP4
/// saved with `.jpg`) are routed to the matching Bot API upload endpoint.
///
/// Explicit `Document` requests are never reclassified because sending uncompressed
/// files as documents is deliberate user/model intent.
pub(super) async fn refine_local_file_kind(path: &Path, requested: TelegramMediaKind) -> TelegramMediaKind {
    if requested == TelegramMediaKind::Document {
        return requested;
    }
    let Some(header_bytes) = read_leading_bytes(path).await else {
        return requested;
    };
    let hint = TypeHint::new().with_optional_file_name(path.to_str());
    let detected = type_id::resolve(&hint, &header_bytes);
    if detected.category == requested.media_category() {
        return requested;
    }
    match TelegramMediaKind::from_media_category(detected.category) {
        Some(corrected) => {
            tracing::warn!(
                path = %path.display(),
                requested = ?requested,
                corrected = ?corrected,
                detected_ext = %detected.extension,
                "Telegram: local attachment magic bytes differ from filename; using detected media kind"
            );
            corrected
        }
        None => requested,
    }
}

async fn read_leading_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut handle = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(err) => {
            tracing::debug!(path = %path.display(), error = %err, "Telegram: unable to open attachment for header sniff");
            return None;
        }
    };
    let mut prefix = Vec::with_capacity(MAGIC_PROBE_WINDOW_BYTES);
    if let Err(err) = (&mut handle)
        .take(MAGIC_PROBE_WINDOW_BYTES as u64)
        .read_to_end(&mut prefix)
        .await
    {
        tracing::debug!(path = %path.display(), error = %err, "Telegram: unable to read attachment magic bytes");
        return None;
    }
    Some(prefix)
}

/// Extract `[KIND:target]` attachment directives from `text`, returning the remaining
/// prose alongside all valid [`OutboundMediaItem`]s. Unknown `[FOO:bar]` brackets stay intact.
pub(super) fn extract_media_directives(text: &str) -> (String, Vec<OutboundMediaItem>) {
    let mut prose = String::with_capacity(text.len());
    let mut directives = Vec::new();
    let mut pos = 0;

    while pos < text.len() {
        let tail = text.get(pos..).unwrap_or("");
        let Some(rel_open) = tail.find('[') else {
            prose.push_str(tail);
            break;
        };

        let abs_open = pos + rel_open;
        prose.push_str(text.get(pos..abs_open).unwrap_or(""));

        let after_open = text.get(abs_open..).unwrap_or("");
        let Some(rel_close) = after_open.find(']') else {
            prose.push_str(after_open);
            break;
        };

        let abs_close = abs_open + rel_close;
        let inner = text.get(abs_open + 1..abs_close).unwrap_or("");

        let maybe_item = inner.split_once(':').and_then(|(raw_kind, raw_target)| {
            let kind = TelegramMediaKind::from_marker_tag(raw_kind)?;
            let location = raw_target.trim();
            (!location.is_empty()).then(|| OutboundMediaItem {
                kind,
                location: location.to_string(),
            })
        });

        if let Some(item) = maybe_item {
            directives.push(item);
        } else {
            prose.push_str(text.get(abs_open..=abs_close).unwrap_or(""));
        }

        pos = abs_close + 1;
    }

    (prose.trim().to_string(), directives)
}

fn bare_location_token(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let unquoted = trimmed.trim_matches(|ch| matches!(ch, '`' | '"' | '\''));
    if unquoted.is_empty() || unquoted.chars().any(char::is_whitespace) {
        return None;
    }
    Some(unquoted.strip_prefix("file://").unwrap_or(unquoted))
}

/// Detect whether `text` is a single standalone local path (that currently exists on disk)
/// or an HTTP(S) media URL with a known media extension.
pub(super) fn parse_standalone_media_path(text: &str) -> Option<OutboundMediaItem> {
    let token = bare_location_token(text)?;
    let kind = media_kind_from_name(token)?;
    if !is_remote_http_url(token) && !Path::new(token).exists() {
        return None;
    }
    Some(OutboundMediaItem {
        kind,
        location: token.to_string(),
    })
}

/// Answer [`crate::channels::traits::Channel::outbound_attachment`] using Telegram's
/// exact marker and bare-path rules (independent of whether a local file exists yet).
pub(super) fn inspect_outbound_attachment(raw_text: &str) -> Option<OutboundAttachment> {
    let cleaned = strip_tool_xml_blocks(raw_text);
    if let Some(first_item) = extract_media_directives(&cleaned).1.first() {
        return Some(OutboundAttachment::Marker(first_item.kind.canonical_gate_label()));
    }
    let token = bare_location_token(&cleaned)?;
    media_kind_from_name(token).map(|_| OutboundAttachment::BarePath)
}

/// Strip internal XML-style tool invocation blocks (`<tool_call>`, `<tool>`, `<invoke>`, etc.)
/// before sending text to Telegram so raw markup never breaks Markdown rendering or leaks internals.
pub(super) fn strip_tool_xml_blocks(input: &str) -> String {
    let mut kept = String::with_capacity(input.len());
    let mut cursor = input;

    while let Some((open_offset, open_tag, close_tag)) = earliest_tool_opener(cursor) {
        kept.push_str(cursor.get(..open_offset).unwrap_or(""));
        let body_after_open = cursor.get(open_offset + open_tag.len()..).unwrap_or("");

        if let Some(close_offset) = body_after_open.find(close_tag) {
            cursor = body_after_open.get(close_offset + close_tag.len()..).unwrap_or("");
            continue;
        }

        if let Some(json_end) = consume_leading_json_payload(body_after_open) {
            cursor = skip_stray_closing_tags(body_after_open.get(json_end..).unwrap_or(""));
            continue;
        }

        // Unclosed tag without valid JSON payload: keep verbatim to avoid eating user prose.
        kept.push_str(cursor.get(open_offset..).unwrap_or(""));
        cursor = "";
        break;
    }

    kept.push_str(cursor);

    while kept.contains("\n\n\n") {
        kept = kept.replace("\n\n\n", "\n\n");
    }
    kept.trim().to_string()
}

fn earliest_tool_opener(haystack: &str) -> Option<(usize, &'static str, &'static str)> {
    TOOL_XML_OPENERS
        .iter()
        .filter_map(|&(open, close)| haystack.find(open).map(|pos| (pos, open, close)))
        .min_by_key(|&(pos, _, _)| pos)
}

fn consume_leading_json_payload(text: &str) -> Option<usize> {
    let ws_trimmed = text.trim_start();
    let leading_ws = text.len().saturating_sub(ws_trimmed.len());

    for (idx, ch) in ws_trimmed.char_indices() {
        if ch != '{' && ch != '[' {
            continue;
        }
        let candidate = ws_trimmed.get(idx..)?;
        let mut stream = serde_json::Deserializer::from_str(candidate).into_iter::<serde_json::Value>();
        if let Some(Ok(_)) = stream.next() {
            let used = stream.byte_offset();
            if used > 0 {
                return Some(leading_ws + idx + used);
            }
        }
    }
    None
}

fn skip_stray_closing_tags(mut rest: &str) -> &str {
    loop {
        let trimmed = rest.trim_start();
        if !trimmed.starts_with("</") {
            return trimmed;
        }
        let Some(gt_idx) = trimmed.find('>') else {
            return "";
        };
        rest = trimmed.get(gt_idx + 1..).unwrap_or("");
    }
}

/// Partition `message` into chunks of at most [`TELEGRAM_CHAR_LIMIT`] Unicode characters,
/// breaking cleanly on newlines or spaces whenever possible.
pub(super) fn split_telegram_text(message: &str) -> Vec<String> {
    if message.chars().count() <= TELEGRAM_CHAR_LIMIT {
        return vec![message.to_string()];
    }

    let mut out = Vec::new();
    let mut rest = message;

    while !rest.is_empty() {
        let cap_byte = rest
            .char_indices()
            .nth(TELEGRAM_CHAR_LIMIT)
            .map_or(rest.len(), |(idx, _)| idx);

        if cap_byte == rest.len() {
            out.push(rest.to_string());
            break;
        }

        let window = rest.get(..cap_byte).unwrap_or(rest);
        let cut_byte = select_telegram_split(window, cap_byte);
        out.push(rest.get(..cut_byte).unwrap_or(window).to_string());
        rest = rest.get(cut_byte..).unwrap_or("");
    }

    out
}

fn select_telegram_split(window: &str, hard_cap: usize) -> usize {
    if let Some(nl) = window.rfind('\n') {
        let chars_before = window.get(..nl).map_or(0, |prefix| prefix.chars().count());
        if chars_before >= TELEGRAM_CHAR_LIMIT / 2 {
            return nl.saturating_add(1);
        }
    }
    if let Some(space) = window.rfind(' ') {
        return space.saturating_add(1);
    }
    hard_cap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_kind_mapping_covers_shared_format_table_and_voice_extensions() {
        let matrix = [
            ("snap.jfif", TelegramMediaKind::Photo),
            ("snap.heic", TelegramMediaKind::Photo),
            ("snap.svg", TelegramMediaKind::Photo),
            ("clip.mp4", TelegramMediaKind::Video),
            ("clip.mov", TelegramMediaKind::Video),
            ("track.mp3", TelegramMediaKind::Audio),
            ("track.flac", TelegramMediaKind::Audio),
            ("memo.ogg", TelegramMediaKind::Voice),
            ("memo.oga", TelegramMediaKind::Voice),
            ("memo.opus", TelegramMediaKind::Voice),
            ("spec.pdf?dl=1", TelegramMediaKind::Document),
            ("archive.zip", TelegramMediaKind::Document),
        ];
        for (filename, expected) in matrix {
            assert_eq!(media_kind_from_name(filename), Some(expected), "failed for {filename}");
        }
        assert_eq!(media_kind_from_name("README"), None);
        assert_eq!(media_kind_from_name("blob.unknownext"), None);
    }

    #[tokio::test]
    async fn refine_local_file_kind_sniffs_header_unless_document_is_explicit() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let disguised_mp4 = dir.path().join("frame.jpg");
        let mut mp4_header = vec![0x00, 0x00, 0x00, 0x18];
        mp4_header.extend_from_slice(b"ftypisom");
        mp4_header.extend_from_slice(&[0_u8; 16]);
        std::fs::write(&disguised_mp4, &mp4_header).expect("test: write mp4 bytes");

        assert_eq!(
            refine_local_file_kind(&disguised_mp4, TelegramMediaKind::Photo).await,
            TelegramMediaKind::Video,
            "MP4 magic bytes inside .jpg should refine Photo -> Video"
        );
        assert_eq!(
            refine_local_file_kind(&disguised_mp4, TelegramMediaKind::Document).await,
            TelegramMediaKind::Document,
            "explicit Document intent must never be overridden"
        );
    }

    #[test]
    fn outbound_attachment_gate_matches_case_insensitive_markers_and_absent_bare_paths() {
        for (input, kind) in [
            ("here [image:/var/a.png]", "IMAGE"),
            ("here [PHOTO:/var/a.png]", "IMAGE"),
            ("here [file:/var/a.bin]", "DOCUMENT"),
            ("here [DOCUMENT:https://example.org/a.pdf]", "DOCUMENT"),
            ("here [voice:/var/a.ogg]", "VOICE"),
            ("here [audio:/var/a.mp3]", "AUDIO"),
            ("here [video:/var/a.mp4]", "VIDEO"),
        ] {
            assert_eq!(
                inspect_outbound_attachment(input),
                Some(OutboundAttachment::Marker(kind))
            );
        }

        let nonexistent = "/nonexistent/prx-absent-check-991a.png";
        assert_eq!(
            inspect_outbound_attachment(nonexistent),
            Some(OutboundAttachment::BarePath)
        );
        assert_eq!(parse_standalone_media_path(nonexistent), None);

        assert_eq!(inspect_outbound_attachment("regular status update"), None);
        assert_eq!(inspect_outbound_attachment("unknown [CUSTOM:/var/x]"), None);
    }

    #[test]
    fn strip_tool_xml_blocks_handles_closed_unclosed_json_and_mismatched_tags() {
        assert_eq!(
            strip_tool_xml_blocks("Before <tool_call>{\"name\":\"ls\"}</tool_call> After"),
            "Before  After"
        );
        assert_eq!(
            strip_tool_xml_blocks("Before <invoke>{\"name\":\"date\"}</invoke> After"),
            "Before  After"
        );
        assert_eq!(
            strip_tool_xml_blocks("Header:\n<tool_call>\n{\"name\":\"uptime\",\"args\":{}}"),
            "Header:"
        );
        assert_eq!(
            strip_tool_xml_blocks("<tool_call>{\"name\":\"uptime\"}</wrong_close>"),
            ""
        );
        assert_eq!(
            strip_tool_xml_blocks("Keep <tool>prose without json"),
            "Keep <tool>prose without json"
        );
    }

    #[test]
    fn split_telegram_text_handles_newline_without_spaces_and_unicode_boundaries() {
        // Regression coverage for early newline (< half window) with ZERO spaces: must not overflow hard_cap!
        let tricky = format!("head\n{}", "z".repeat(TELEGRAM_CHAR_LIMIT + 50));
        let parts = split_telegram_text(&tricky);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.chars().count() <= TELEGRAM_CHAR_LIMIT));
        assert_eq!(parts.concat(), tricky);

        let emojis = "🎉".repeat(TELEGRAM_CHAR_LIMIT + 10);
        let emoji_parts = split_telegram_text(&emojis);
        assert_eq!(emoji_parts.len(), 2);
        assert_eq!(
            emoji_parts.first().map_or(0, |p| p.chars().count()),
            TELEGRAM_CHAR_LIMIT
        );
        assert_eq!(emoji_parts.get(1).map_or(0, |p| p.chars().count()), 10);
    }
}
