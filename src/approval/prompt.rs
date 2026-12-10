//! Compact argument preview formatting and blocking terminal prompt adapter.

use super::types::{ApprovalRequest, ApprovalResponse};
use serde_json::Value;
use std::io::{self, BufRead, Write};

const FIELD_VALUE_CHAR_CAP: usize = 80;
const SCALAR_PREVIEW_CHAR_CAP: usize = 120;

/// Format tool arguments into a bounded, single-line human-readable preview.
#[must_use]
pub(super) fn format_argument_preview(payload: &Value) -> String {
    if let Value::Object(fields) = payload {
        let mut rendered = Vec::with_capacity(fields.len());
        for (field_name, field_val) in fields {
            let excerpt = match field_val {
                Value::String(text) => clip_chars(text, FIELD_VALUE_CHAR_CAP),
                non_string => {
                    let encoded = non_string.to_string();
                    clip_chars(&encoded, FIELD_VALUE_CHAR_CAP)
                }
            };
            rendered.push(format!("{field_name}: {excerpt}"));
        }
        return rendered.join(", ");
    }

    let serialized = payload.to_string();
    clip_chars(&serialized, SCALAR_PREVIEW_CHAR_CAP)
}

fn clip_chars(source: &str, max_codepoints: usize) -> String {
    let mut iter = source.chars();
    let prefix: String = iter.by_ref().take(max_codepoints).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// Read an operator `[Y/N/A]` confirmation from standard input for CLI sessions.
pub(super) fn read_terminal_verdict(pending: &ApprovalRequest) -> ApprovalResponse {
    let preview = format_argument_preview(&pending.arguments);
    let target_tool = &pending.tool_name;

    eprintln!();
    eprintln!("Tool confirmation requested: {target_tool}");
    eprintln!("   {preview}");
    eprint!("   [Y]es / [N]o / [A]lways for {target_tool}: ");
    let _ = io::stderr().flush();

    let mut buffer = String::new();
    let read_result = io::stdin().lock().read_line(&mut buffer);
    if read_result.is_err() {
        return ApprovalResponse::No;
    }

    parse_reply_token(&buffer)
}

fn parse_reply_token(raw_line: &str) -> ApprovalResponse {
    let normalized = raw_line.trim();
    if normalized.eq_ignore_ascii_case("y") || normalized.eq_ignore_ascii_case("yes") {
        ApprovalResponse::Yes
    } else if normalized.eq_ignore_ascii_case("a") || normalized.eq_ignore_ascii_case("always") {
        ApprovalResponse::Always
    } else {
        ApprovalResponse::No
    }
}
