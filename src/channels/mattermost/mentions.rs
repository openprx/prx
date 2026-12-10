//! Mattermost `@username` and post metadata mention detection and stripping.

const fn is_valid_username_byte(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')
}

/// Locate all `@<bot_username>` byte spans in `body` (ASCII case-insensitive, bounded by non-username chars).
pub(super) fn locate_username_mentions(body: &str, bot_username: &str) -> Vec<(usize, usize)> {
    if bot_username.is_empty() {
        return Vec::new();
    }

    let needle = format!("@{}", bot_username.to_ascii_lowercase());
    let needle_bytes = needle.as_bytes();
    let needle_len = needle_bytes.len();
    let haystack_bytes = body.as_bytes();

    let mut ranges = Vec::new();
    let mut offset = 0;

    while let Some(candidate) = haystack_bytes.get(offset..offset + needle_len) {
        let matches_handle = candidate.first() == Some(&b'@')
            && candidate
                .iter()
                .zip(needle_bytes.iter())
                .all(|(lhs, rhs)| lhs.eq_ignore_ascii_case(rhs));

        if matches_handle {
            let span_end = offset + needle_len;
            let boundary_after = body
                .get(span_end..)
                .and_then(|suffix| suffix.chars().next())
                .is_none_or(|next_ch| !is_valid_username_byte(next_ch));

            if boundary_after {
                ranges.push((offset, span_end));
                offset = span_end;
                continue;
            }
        }

        let advance = body
            .get(offset..)
            .and_then(|tail| tail.chars().next())
            .map_or(1, char::len_utf8);
        offset += advance;
    }

    ranges
}

pub(super) fn metadata_lists_bot_id(post_json: &serde_json::Value, bot_user_id: &str) -> bool {
    !bot_user_id.is_empty()
        && post_json
            .get("metadata")
            .and_then(|meta| meta.get("mentions"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(bot_user_id)))
}

/// Verify that `post_json` mentions the bot and return the cleaned message body with `@bot` stripped.
pub(super) fn extract_mentioned_body(
    raw_text: &str,
    bot_user_id: &str,
    bot_username: &str,
    post_json: &serde_json::Value,
) -> Option<String> {
    let spans = locate_username_mentions(raw_text, bot_username);
    let mentioned_in_meta = metadata_lists_bot_id(post_json, bot_user_id);

    if spans.is_empty() && !mentioned_in_meta {
        return None;
    }

    let stripped = if spans.is_empty() {
        raw_text.to_owned()
    } else {
        let mut assembled = String::with_capacity(raw_text.len());
        let mut cursor = 0;
        for (start, end) in spans {
            if let Some(prefix) = raw_text.get(cursor..start) {
                assembled.push_str(prefix);
            }
            assembled.push(' ');
            cursor = end;
        }
        if let Some(remainder) = raw_text.get(cursor..) {
            assembled.push_str(remainder);
        }
        assembled
    };

    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn has_mention(body: &str, bot_id: &str, bot_handle: &str, post: &serde_json::Value) -> bool {
        !locate_username_mentions(body, bot_handle).is_empty() || metadata_lists_bot_id(post, bot_id)
    }

    #[test]
    fn handle_detector_enforces_username_boundaries_and_case_insensitivity() {
        let empty = json!({});
        assert!(has_mention("@prx_bot status", "b1", "prx_bot", &empty));
        assert!(has_mention("ping @PRX_BOT", "b1", "prx_bot", &empty));
        assert!(has_mention("@prx_bot, check logs", "b1", "prx_bot", &empty));
        assert!(!has_mention("@prx_bot_extra hello", "b1", "prx_bot", &empty));
        assert!(!has_mention("@other_bot hello", "b1", "prx_bot", &empty));
        assert!(
            has_mention("@prx_bot_extra skip, @prx_bot run", "b1", "prx_bot", &empty),
            "later exact handle after longer prefix handle must still match"
        );
        assert!(!has_mention("plain text", "b1", "", &empty));
    }

    #[test]
    fn mention_extractor_strips_handles_and_honors_metadata_array() {
        let empty = json!({});
        assert_eq!(
            extract_mentioned_body("  @prx_bot  deploy now  ", "b1", "prx_bot", &empty).as_deref(),
            Some("deploy now")
        );
        assert_eq!(
            extract_mentioned_body("@prx_bot one @prx_bot two", "b1", "prx_bot", &empty).as_deref(),
            Some("one   two")
        );
        assert_eq!(
            extract_mentioned_body("@prx_bot keep @prx_bot_other intact", "b1", "prx_bot", &empty).as_deref(),
            Some("keep @prx_bot_other intact")
        );
        assert!(
            extract_mentioned_body("@prx_bot", "b1", "prx_bot", &empty).is_none(),
            "post containing solely the mention must yield None"
        );
        assert!(extract_mentioned_body("hello team", "b1", "prx_bot", &empty).is_none());

        let with_meta = json!({
            "metadata": {
                "mentions": ["b1"]
            }
        });
        assert_eq!(
            extract_mentioned_body("check pipeline", "b1", "prx_bot", &with_meta).as_deref(),
            Some("check pipeline"),
            "metadata mention without literal @handle must preserve message text"
        );
    }
}
