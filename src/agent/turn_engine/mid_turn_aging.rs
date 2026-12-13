//! Progressive mid-turn aging of stale tool-result messages.
//!
//! During long autonomous coding turns with many tool rounds, early tool outputs
//! (large `file_read`, `code_search`, or `shell` logs) remain in `history` even
//! after the model has acted on them. Once total tool-result bytes exceed
//! [`SOFT_TOOL_HISTORY_BYTES`], this pass folds older tool outputs outside the
//! newest [`KEEP_RECENT_MESSAGES`] window into a compact head+tail stub while
//! preserving native `tool_call_id` fields and `[document_ingest_ref]` blocks
//! verbatim.

use crate::agent::turn_contracts::TOOL_RESULTS_PREFIX;
use crate::providers::ChatMessage;
use serde_json::Value;

/// Number of most-recent history messages kept untouched by mid-turn aging.
const KEEP_RECENT_MESSAGES: usize = 6;

/// Soft threshold (48 KiB) on total bytes across tool-result messages before
/// older tool outputs are aged.
const SOFT_TOOL_HISTORY_BYTES: usize = 49_152;

/// Minimum byte length for an individual older tool-result payload to be folded.
const FOLD_THRESHOLD_BYTES: usize = 1_536;

/// Leading bytes preserved when folding a stale tool output.
const HEAD_BYTES: usize = 320;

/// Trailing bytes preserved so tail error summaries remain visible after aging.
const TAIL_BYTES: usize = 240;

const AGED_MARKER_PREFIX: &str = "[aged_tool_output";
const DOC_REF_OPEN: &str = "[document_ingest_ref]";
const DOC_REF_CLOSE: &str = "[/document_ingest_ref]";

fn is_tool_result_message(msg: &ChatMessage) -> bool {
    msg.role == "tool" || msg.content.starts_with(TOOL_RESULTS_PREFIX)
}

fn is_already_aged(text: &str) -> bool {
    text.contains(AGED_MARKER_PREFIX)
}

fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let end = text
        .char_indices()
        .map(|(idx, _)| idx)
        .take_while(|&idx| idx <= max_bytes)
        .last()
        .unwrap_or(0);
    text.get(..end).unwrap_or("")
}

fn utf8_suffix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let target = text.len().saturating_sub(max_bytes);
    let start = text
        .char_indices()
        .map(|(idx, _)| idx)
        .find(|&idx| idx >= target)
        .unwrap_or(text.len());
    text.get(start..).unwrap_or("")
}

/// Extract all verbatim `[document_ingest_ref]...[/document_ingest_ref]` blocks
/// together with the byte offset of the first block and the end offset of the
/// last block.
fn extract_document_ingest_refs(text: &str) -> Option<(usize, usize, String)> {
    let mut cursor = 0usize;
    let mut first_start: Option<usize> = None;
    let mut last_end = 0usize;
    let mut blocks: Vec<&str> = Vec::new();

    while let Some(slice) = text.get(cursor..) {
        let Some(rel_open) = slice.find(DOC_REF_OPEN) else {
            break;
        };
        let open_pos = cursor.saturating_add(rel_open);
        let after_open = open_pos.saturating_add(DOC_REF_OPEN.len());
        let Some(tail) = text.get(after_open..) else {
            break;
        };
        let Some(rel_close) = tail.find(DOC_REF_CLOSE) else {
            break;
        };
        let end_pos = after_open.saturating_add(rel_close).saturating_add(DOC_REF_CLOSE.len());
        if let Some(block) = text.get(open_pos..end_pos) {
            if first_start.is_none() {
                first_start = Some(open_pos);
            }
            last_end = end_pos;
            blocks.push(block);
        }
        cursor = end_pos;
    }

    first_start.map(|start| (start, last_end, blocks.join("\n")))
}

fn fold_tool_output(text: &str) -> String {
    if let Some((first_ref_start, last_ref_end, refs_block)) = extract_document_ingest_refs(text) {
        let head = utf8_prefix(text, HEAD_BYTES.min(first_ref_start));
        let trailing_after_refs = text.get(last_ref_end..).unwrap_or("");
        let trailing_tail = if trailing_after_refs.trim().is_empty() {
            ""
        } else {
            utf8_suffix(trailing_after_refs, TAIL_BYTES)
        };
        let preserved = head
            .len()
            .saturating_add(refs_block.len())
            .saturating_add(trailing_tail.len());
        let omitted = text.len().saturating_sub(preserved);
        if trailing_tail.is_empty() {
            return format!(
                "{head}\n... [aged_tool_output: omitted {omitted} bytes from earlier round; re-read or use document_get_chunk if needed] ...\n{refs_block}"
            );
        }
        return format!(
            "{head}\n... [aged_tool_output: omitted {omitted} bytes from earlier round; re-read or use document_get_chunk if needed] ...\n{refs_block}\n{trailing_tail}"
        );
    }

    let head = utf8_prefix(text, HEAD_BYTES);
    let tail = utf8_suffix(text, TAIL_BYTES);
    let omitted = text.len().saturating_sub(head.len().saturating_add(tail.len()));
    format!(
        "{head}\n... [aged_tool_output: omitted {omitted} bytes from earlier round; re-read or use document_get_chunk if needed] ...\n{tail}"
    )
}

/// Fold oversized older tool-result messages in `history` when total tool-result
/// volume exceeds [`SOFT_TOOL_HISTORY_BYTES`].
///
/// Never modifies index `0` (system prompt), the newest [`KEEP_RECENT_MESSAGES`]
/// entries, or non-tool messages unless they start with [`TOOL_RESULTS_PREFIX`].
/// Returns the number of messages that were aged.
pub(super) fn age_stale_tool_results(history: &mut [ChatMessage]) -> usize {
    let total_tool_bytes: usize = history
        .iter()
        .filter(|msg| is_tool_result_message(msg))
        .map(|msg| msg.content.len())
        .sum();
    if total_tool_bytes <= SOFT_TOOL_HISTORY_BYTES {
        return 0;
    }

    let eligible_end = history.len().saturating_sub(KEEP_RECENT_MESSAGES);
    if eligible_end <= 1 {
        return 0;
    }

    let mut aged_count = 0usize;
    for msg in history.iter_mut().take(eligible_end).skip(1) {
        if !is_tool_result_message(msg) {
            continue;
        }
        if msg.content.len() <= FOLD_THRESHOLD_BYTES || is_already_aged(&msg.content) {
            continue;
        }

        if msg.role == "tool"
            && let Ok(mut parsed) = serde_json::from_str::<Value>(&msg.content)
            && let Some(obj) = parsed.as_object_mut()
            && obj.get("tool_call_id").and_then(Value::as_str).is_some()
        {
            if let Some(content_val) = obj.get("content") {
                let raw_content = match content_val.as_str() {
                    Some(s) => s.to_owned(),
                    None => {
                        let Ok(serialized) = serde_json::to_string(content_val) else {
                            continue;
                        };
                        serialized
                    }
                };
                if raw_content.len() <= FOLD_THRESHOLD_BYTES || is_already_aged(&raw_content) {
                    continue;
                }
                let folded = fold_tool_output(&raw_content);
                if folded.len() < raw_content.len() {
                    obj.insert("content".to_owned(), Value::String(folded));
                    if let Ok(serialized) = serde_json::to_string(&parsed)
                        && serialized.len() < msg.content.len()
                    {
                        msg.content = serialized;
                        aged_count = aged_count.saturating_add(1);
                    }
                }
            }
            continue;
        }

        let folded = fold_tool_output(&msg.content);
        if folded.len() < msg.content.len() {
            msg.content = folded;
            aged_count = aged_count.saturating_add(1);
        }
    }

    aged_count
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn native_tool_msg(call_id: &str, body: &str) -> ChatMessage {
        ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": call_id,
                "content": body,
            })
            .to_string(),
        )
    }

    #[test]
    fn skips_aging_when_below_soft_threshold() {
        let mut history = vec![
            ChatMessage::system("system prompt"),
            native_tool_msg("call_1", &"a".repeat(3_000)),
            ChatMessage::assistant("ok"),
            ChatMessage::user("next"),
            ChatMessage::assistant("working"),
            ChatMessage::user("continue"),
            ChatMessage::assistant("done"),
            ChatMessage::user("thanks"),
        ];
        let before = history[1].content.clone();
        assert_eq!(age_stale_tool_results(&mut history), 0);
        assert_eq!(history[1].content, before);
    }

    #[test]
    fn ages_old_native_tool_outputs_preserving_call_id_recent_window_and_system() {
        let old_body = format!("HEAD_MARKER_{}_TAIL_ERROR_SUMMARY", "x".repeat(30_000));
        let recent_body = format!("RECENT_START_{}_RECENT_END", "y".repeat(30_000));
        let mut history = vec![
            ChatMessage::system(format!("{TOOL_RESULTS_PREFIX}\n{}", "s".repeat(3_000))),
            ChatMessage::user("u".repeat(3_000)),
            native_tool_msg("call_old_42", &old_body),
            ChatMessage::assistant("a".repeat(3_000)),
            // Newest 6 messages start here (indices 4..10)
            ChatMessage::user("recent 1"),
            ChatMessage::assistant("recent 2"),
            native_tool_msg("call_recent_99", &recent_body),
            ChatMessage::assistant("recent 4"),
            ChatMessage::user("recent 5"),
            ChatMessage::assistant("recent 6"),
        ];

        let system_before = history[0].content.clone();
        let user_before = history[1].content.clone();
        let recent_before = history[6].content.clone();

        let aged = age_stale_tool_results(&mut history);
        assert_eq!(aged, 1);

        // Index 0, non-tool user message, and recent window stay intact.
        assert_eq!(history[0].content, system_before);
        assert_eq!(history[1].content, user_before);
        assert_eq!(history[6].content, recent_before);

        // Aged native tool message preserves tool_call_id, head, marker, and tail.
        let parsed: Value = serde_json::from_str(&history[2].content).expect("valid native tool json");
        assert_eq!(parsed["tool_call_id"], "call_old_42");
        let content = parsed["content"].as_str().expect("string content");
        assert!(content.starts_with("HEAD_MARKER_"));
        assert!(content.contains("[aged_tool_output: omitted "));
        assert!(content.ends_with("_TAIL_ERROR_SUMMARY"));
        assert!(content.len() < 1_024);

        // Idempotent on second pass.
        assert_eq!(age_stale_tool_results(&mut history), 0);
    }

    #[test]
    fn preserves_document_ingest_ref_and_prompt_mode_prefix() {
        let doc_ref = "[document_ingest_ref]\ndocument_id: doc_abc\nchunks: 4\n[/document_ingest_ref]";
        let prompt_tool = format!(
            "{TOOL_RESULTS_PREFIX}\n<tool_result name=\"shell\">\n{}\n\n{doc_ref}\n</tool_result>",
            "line of output\n".repeat(4_000)
        );
        let mut history = vec![
            ChatMessage::system("sys"),
            ChatMessage::user(prompt_tool),
            ChatMessage::assistant("step 1"),
            ChatMessage::user("step 2"),
            ChatMessage::assistant("step 3"),
            ChatMessage::user("step 4"),
            ChatMessage::assistant("step 5"),
            ChatMessage::user("step 6"),
        ];

        assert_eq!(age_stale_tool_results(&mut history), 1);
        assert!(history[1].content.starts_with(TOOL_RESULTS_PREFIX));
        assert!(history[1].content.contains("[aged_tool_output: omitted "));
        assert!(history[1].content.contains(doc_ref));
        assert_eq!(age_stale_tool_results(&mut history), 0);
    }

    #[test]
    fn handles_multibyte_utf8_boundaries_safely() {
        let multibyte = "🦀αβγ€".repeat(4_000);
        let mut history = vec![
            ChatMessage::system("sys"),
            native_tool_msg("call_utf8", &multibyte),
            ChatMessage::assistant("1"),
            ChatMessage::user("2"),
            ChatMessage::assistant("3"),
            ChatMessage::user("4"),
            ChatMessage::assistant("5"),
            ChatMessage::user("6"),
        ];

        assert_eq!(age_stale_tool_results(&mut history), 1);
        let parsed: Value = serde_json::from_str(&history[1].content).expect("valid utf-8 json");
        let content = parsed["content"].as_str().expect("string content");
        assert!(content.contains("[aged_tool_output: omitted "));
        assert!(content.starts_with("🦀"));
        assert!(content.ends_with("€"));
    }

    #[test]
    fn preserves_document_ingest_ref_and_trailing_error_trace() {
        let doc_ref = "[document_ingest_ref]\ndocument_id: doc_xyz\nchunks: 7\n[/document_ingest_ref]";
        let trailing_error = "ERROR: panic at src/engine.rs:142 — unexpected EOF";
        let body = format!(
            "HEADER_LOG\n{}\n{doc_ref}\n{}\n🦀{trailing_error}",
            "verbose build line\n".repeat(2_000),
            "post-ref diagnostic padding\n".repeat(400),
        );
        let mut history = vec![
            ChatMessage::system("sys"),
            native_tool_msg("call_doc_err", &body),
            ChatMessage::assistant("1"),
            ChatMessage::user("2"),
            ChatMessage::assistant("3"),
            ChatMessage::user("4"),
            ChatMessage::assistant("5"),
            ChatMessage::user("6"),
        ];

        assert_eq!(age_stale_tool_results(&mut history), 1);
        let parsed: Value = serde_json::from_str(&history[1].content).expect("valid native tool json");
        assert_eq!(parsed["tool_call_id"], "call_doc_err");
        let content = parsed["content"].as_str().expect("string content");
        assert!(content.contains("[aged_tool_output: omitted "));
        assert!(content.contains(doc_ref), "verbatim doc_ref must be preserved");
        assert!(
            content.contains(trailing_error),
            "trailing error after doc_ref must be preserved: {content}"
        );
        assert!(content.ends_with(trailing_error));
    }

    #[test]
    fn ages_native_tool_non_string_json_content_preserving_envelope() {
        let items: Vec<Value> = (0..1_200)
            .map(|i| serde_json::json!({"id": i, "status": "ok", "detail": "payload_entry_record"}))
            .collect();
        let envelope_array = ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": "call_arr_1",
                "name": "structured_query",
                "content": items,
            })
            .to_string(),
        );
        let envelope_object = ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": "call_obj_2",
                "is_error": true,
                "content": {
                    "summary": "failure",
                    "trace": "x".repeat(20_000),
                    "tail_marker": "END_TRACE_TOKEN",
                },
            })
            .to_string(),
        );
        let mut history = vec![
            ChatMessage::system("sys"),
            envelope_array,
            envelope_object,
            ChatMessage::assistant("1"),
            ChatMessage::user("2"),
            ChatMessage::assistant("3"),
            ChatMessage::user("4"),
            ChatMessage::assistant("5"),
            ChatMessage::user("6"),
        ];

        assert_eq!(age_stale_tool_results(&mut history), 2);

        let parsed_arr: Value = serde_json::from_str(&history[1].content).expect("array envelope stays valid json");
        assert_eq!(parsed_arr["tool_call_id"], "call_arr_1");
        assert_eq!(parsed_arr["name"], "structured_query");
        let arr_content = parsed_arr["content"].as_str().expect("aged string content");
        assert!(arr_content.contains("[aged_tool_output: omitted "));
        assert!(arr_content.len() < 1_024);

        let parsed_obj: Value = serde_json::from_str(&history[2].content).expect("object envelope stays valid json");
        assert_eq!(parsed_obj["tool_call_id"], "call_obj_2");
        assert_eq!(parsed_obj["is_error"], true);
        let obj_content = parsed_obj["content"].as_str().expect("aged string content");
        assert!(obj_content.contains("[aged_tool_output: omitted "));
        assert!(obj_content.contains("END_TRACE_TOKEN"));
        assert!(obj_content.len() < 1_024);

        // Idempotent on second pass.
        assert_eq!(age_stale_tool_results(&mut history), 0);
    }

    #[test]
    fn skips_native_tool_aging_when_serialized_envelope_would_grow() {
        // Dense array of small quoted strings (~1.6 KiB) where escaping every quote inside a
        // folded string would expand the final JSON envelope if unchecked.
        let dense_items: Vec<&str> = vec!["a"; 400];
        let borderline = ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": "call_border",
                "content": dense_items,
            })
            .to_string(),
        );
        let original = borderline.content.clone();
        let padding = native_tool_msg("call_pad", &"p".repeat(55_000));
        let mut history = vec![
            ChatMessage::system("sys"),
            borderline,
            padding,
            ChatMessage::assistant("1"),
            ChatMessage::user("2"),
            ChatMessage::assistant("3"),
            ChatMessage::user("4"),
            ChatMessage::assistant("5"),
            ChatMessage::user("6"),
        ];

        age_stale_tool_results(&mut history);
        assert!(
            history[1].content.len() <= original.len(),
            "aged serialized envelope must never exceed original byte size ({} > {})",
            history[1].content.len(),
            original.len()
        );
    }
}
