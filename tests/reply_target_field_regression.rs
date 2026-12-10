//! Source-tree regression check forbidding reintroduction of `.reply_to` / `reply_to:` field syntax.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const FORBIDDEN_FIELD_NAME: &str = "reply_to";
const MAX_RUST_FILE_BYTES: u64 = 2_097_152;
const MAX_DIRECTORY_DEPTH: usize = 16;

const fn is_rust_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn contains_legacy_field_syntax(source_line: &str) -> bool {
    let raw = source_line.as_bytes();
    let needle_len = FORBIDDEN_FIELD_NAME.len();
    let mut cursor = 0usize;

    while let Some(tail_slice) = source_line.get(cursor..) {
        let Some(offset) = tail_slice.find(FORBIDDEN_FIELD_NAME) else {
            break;
        };
        let match_pos = cursor + offset;
        let match_end = match_pos + needle_len;

        let attached_left = match_pos
            .checked_sub(1)
            .and_then(|i| raw.get(i))
            .copied()
            .is_some_and(is_rust_ident_byte);
        let attached_right = raw.get(match_end).copied().is_some_and(is_rust_ident_byte);

        if !attached_left && !attached_right {
            let dot_member = match_pos.checked_sub(1).and_then(|i| raw.get(i)) == Some(&b'.');

            let mut lookahead = match_end;
            while raw.get(lookahead).is_some_and(u8::is_ascii_whitespace) {
                lookahead += 1;
            }
            let colon_field = raw.get(lookahead) == Some(&b':') && raw.get(lookahead + 1) != Some(&b':');

            if dot_member || colon_field {
                return true;
            }
        }

        cursor = match_end;
    }

    false
}

fn gather_rust_sources(dir: &Path, depth: usize, acc: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    anyhow::ensure!(depth <= MAX_DIRECTORY_DEPTH, "directory recursion limit exceeded");
    for item in fs::read_dir(dir)? {
        let candidate = item?.path();
        if candidate.is_dir() {
            gather_rust_sources(&candidate, depth + 1, acc)?;
        } else if candidate.extension().and_then(|e| e.to_str()) == Some("rs") {
            acc.push(candidate);
        }
    }
    Ok(())
}

fn read_bounded_utf8(path: &Path) -> anyhow::Result<String> {
    let mut buf = String::new();
    let count = File::open(path)?
        .take(MAX_RUST_FILE_BYTES + 1)
        .read_to_string(&mut buf)?;
    anyhow::ensure!(
        u64::try_from(count).unwrap_or(u64::MAX) <= MAX_RUST_FILE_BYTES,
        "source file {} exceeded bounded scan cap",
        path.display()
    );
    Ok(buf)
}

#[test]
fn production_rust_tree_uses_reply_target_instead_of_legacy_field() -> anyhow::Result<()> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_root = repo_root.join("src");
    let mut files = Vec::new();
    gather_rust_sources(&src_root, 0, &mut files)?;
    files.sort();

    let mut hits = Vec::new();
    for file in &files {
        let text = read_bounded_utf8(file)?;
        let rel_display = file.strip_prefix(&repo_root).unwrap_or(file).display();
        for (idx, line) in text.lines().enumerate() {
            if contains_legacy_field_syntax(line) {
                hits.push(format!("{rel_display}:{}: {}", idx + 1, line.trim()));
            }
        }
    }

    assert!(
        hits.is_empty(),
        "forbidden `.reply_to` or `reply_to:` field syntax detected under src/:\n{}",
        hits.join("\n")
    );
    Ok(())
}

#[test]
fn detector_distinguishes_exact_field_forms_from_compound_identifiers() {
    let positive_samples = [
        "let dest = inbound.reply_to;",
        "reply_to: String::new(),",
        "   reply_to   : Some(route),",
        "in_reply_to: msg.reply_to,",
    ];
    for sample in positive_samples {
        assert!(
            contains_legacy_field_syntax(sample),
            "expected legacy field detector to flag: {sample}"
        );
    }

    let negative_samples = [
        "let route = inbound.reply_target;",
        "reply_to_sender_jid: jid,",
        "let parent = parsed.reply_to_id;",
        "self.reply_to_display.as_deref()",
        "in_reply_to: Some(parent_id),",
        "in_reply_to : Some(parent_id),",
        "let msg_in_reply_to = envelope.in_reply_to;",
        "let reply_to = compute_route();",
        "// historical note mentioning reply_to without field punctuation",
    ];
    for sample in negative_samples {
        assert!(
            !contains_legacy_field_syntax(sample),
            "expected legacy field detector to ignore compound or non-field usage: {sample}"
        );
    }
}
