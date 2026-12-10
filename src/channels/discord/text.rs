//! Token decoding, mention tag inspection, and 2,000-character message chunking for Discord.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

/// Maximum character count accepted by Discord's `POST /channels/{id}/messages` endpoint.
pub(super) const DISCORD_CHAR_CAP: usize = 2000;

/// Decode the bot user snowflake encoded in the first dot-separated segment of a Discord token.
pub(super) fn decode_bot_snowflake_from_token(raw_token: &str) -> Option<String> {
    let prefix = raw_token.split('.').next()?;
    if prefix.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(prefix)
        .or_else(|_| STANDARD_NO_PAD.decode(prefix))
        .or_else(|_| URL_SAFE.decode(prefix))
        .or_else(|_| STANDARD.decode(prefix))
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Check whether `content` contains `<@bot_id>` or `<@!bot_id>`.
pub(super) fn text_mentions_bot_id(content: &str, bot_id: &str) -> bool {
    if bot_id.is_empty() {
        return false;
    }
    let direct_tag = format!("<@{bot_id}>");
    let nickname_tag = format!("<@!{bot_id}>");
    content.contains(&direct_tag) || content.contains(&nickname_tag)
}

/// Remove `<@bot_id>` and `<@!bot_id>` tokens from `content` and trim outer whitespace.
pub(super) fn strip_bot_mention_tokens(content: &str, bot_id: &str) -> String {
    if bot_id.is_empty() {
        return content.trim().to_string();
    }
    let direct_tag = format!("<@{bot_id}>");
    let nickname_tag = format!("<@!{bot_id}>");
    content
        .replace(&direct_tag, " ")
        .replace(&nickname_tag, " ")
        .trim()
        .to_string()
}

/// Partition `text` into chunks of at most [`DISCORD_CHAR_CAP`] Unicode scalar values,
/// preferring newline splits in the second half of the window, then spaces, then hard cuts.
pub(super) fn partition_discord_message(text: &str) -> Vec<String> {
    if text.chars().count() <= DISCORD_CHAR_CAP {
        return vec![text.to_string()];
    }

    let mut segments = Vec::new();
    let mut cursor = text;

    while !cursor.is_empty() {
        let limit_byte = cursor
            .char_indices()
            .nth(DISCORD_CHAR_CAP)
            .map_or(cursor.len(), |(idx, _)| idx);

        if limit_byte == cursor.len() {
            segments.push(cursor.to_string());
            break;
        }

        let window = cursor.get(..limit_byte).unwrap_or(cursor);
        let split_byte = choose_break_offset(window, limit_byte);
        let piece = cursor.get(..split_byte).unwrap_or(window);
        segments.push(piece.to_string());
        cursor = cursor.get(split_byte..).unwrap_or("");
    }

    segments
}

fn choose_break_offset(window: &str, fallback_end: usize) -> usize {
    if let Some(nl_pos) = window.rfind('\n') {
        let prefix_chars = window.get(..nl_pos).map_or(0, |head| head.chars().count());
        if prefix_chars >= DISCORD_CHAR_CAP / 2 {
            return nl_pos.saturating_add(1);
        }
    }
    if let Some(sp_pos) = window.rfind(' ') {
        return sp_pos.saturating_add(1);
    }
    fallback_end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_bot_snowflake_handles_valid_empty_and_corrupt_tokens() {
        assert_eq!(
            decode_bot_snowflake_from_token("MTIzNDU2Nzg5.fake_ts.fake_sig").as_deref(),
            Some("123456789")
        );
        assert_eq!(decode_bot_snowflake_from_token(""), None);
        assert_eq!(decode_bot_snowflake_from_token("!!!!.ts.sig"), None);
    }

    #[test]
    fn mention_helpers_recognize_and_strip_plain_and_nick_tags() {
        assert!(text_mentions_bot_id("ping <@4242>", "4242"));
        assert!(text_mentions_bot_id("ping <@!4242>", "4242"));
        assert!(!text_mentions_bot_id("ping <@9999>", "4242"));
        assert!(!text_mentions_bot_id("ping <@4242>", ""));

        assert_eq!(
            strip_bot_mention_tokens("  <@!4242> deploy status ", "4242"),
            "deploy status"
        );
        assert_eq!(strip_bot_mention_tokens("<@4242>", "4242"), "");
    }

    #[test]
    fn partition_discord_message_respects_char_bound_and_preserves_multibyte_content() {
        assert_eq!(partition_discord_message(""), vec![""]);
        assert_eq!(partition_discord_message("short"), vec!["short"]);

        let exact = "x".repeat(DISCORD_CHAR_CAP);
        assert_eq!(partition_discord_message(&exact).len(), 1);

        let over_by_one = "x".repeat(DISCORD_CHAR_CAP + 1);
        let two = partition_discord_message(&over_by_one);
        assert_eq!(two.len(), 2);
        assert_eq!(two.first().map_or(0, |s| s.chars().count()), DISCORD_CHAR_CAP);
        assert_eq!(two.get(1).map_or(0, |s| s.chars().count()), 1);

        let newline_aligned = format!("{}\n{}", "a".repeat(1600), "b".repeat(600));
        let nl_parts = partition_discord_message(&newline_aligned);
        assert_eq!(nl_parts.len(), 2);
        assert!(nl_parts.first().is_some_and(|s| s.ends_with('\n')));
        assert!(nl_parts.get(1).is_some_and(|s| s.starts_with('b')));

        let emoji_stream = "🦀🎉".repeat(1300);
        let emoji_parts = partition_discord_message(&emoji_stream);
        assert!(emoji_parts.len() >= 2);
        for part in &emoji_parts {
            assert!(part.chars().count() <= DISCORD_CHAR_CAP);
        }
        assert_eq!(emoji_parts.concat(), emoji_stream);
    }
}
