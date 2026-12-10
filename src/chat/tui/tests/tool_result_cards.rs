#![cfg(test)]

use super::*;
use crate::chat::tui::tool_rows::{ToolCallView, push_tool_run};

// ── P2-7: ToolResult card tests ──────────────────────────────────────────

#[test]
fn push_tool_result_started_inserts_running_card() {
    let mut state = TuiState::new("p", "m");
    state.push_tool_result_started("shell", r#"{"command":"ls -la /tmp"}"#);
    let idx = state.last_tool_result_index().expect("test: tool result exists");
    let line = state.conversation_lines.get(idx).expect("test: idx valid");
    match line {
        ConversationLine::ToolResult {
            tool_name,
            args_full,
            status,
            result,
            folded,
            elapsed_ms,
            args_preview,
            ..
        } => {
            assert_eq!(tool_name, "shell");
            assert_eq!(args_full, r#"{"command":"ls -la /tmp"}"#);
            assert_eq!(*status, ToolStatus::Running);
            assert!(result.is_none());
            assert!(*folded, "default state is folded");
            assert!(elapsed_ms.is_none());
            assert_eq!(args_preview, r#"command="ls -la /tmp""#);
        }
        other => panic!("test: expected ToolResult, got {other:?}"),
    }
}

#[test]
fn file_edit_and_write_cards_default_folded() {
    for tool_name in ["file_edit", "file_write"] {
        let mut state = TuiState::new("p", "m");
        state.push_tool_result_started(tool_name, r#"{"path":"src/lib.rs"}"#);
        let idx = state.last_tool_result_index().expect("test: tool result exists");
        match state.conversation_lines.get(idx).expect("test: idx valid") {
            ConversationLine::ToolResult { folded, .. } => {
                assert!(*folded, "{tool_name} should default to folded");
            }
            other => panic!("test: expected ToolResult, got {other:?}"),
        }
    }
}

#[test]
fn args_preview_truncates_long_input_and_collapses_newlines() {
    let raw = "x".repeat(150);
    let prev = build_args_preview(&raw, ARGS_PREVIEW_MAX_CHARS, ARGS_PREVIEW_ELLIPSIS);
    // 80 chars + 1-char unicode ellipsis → 81 chars total.
    assert_eq!(prev.chars().count(), ARGS_PREVIEW_MAX_CHARS + 1);
    assert!(prev.ends_with(ARGS_PREVIEW_ELLIPSIS));

    let multiline = "line1\n  line2\nline3";
    let prev2 = build_args_preview(multiline, ARGS_PREVIEW_MAX_CHARS, ARGS_PREVIEW_ELLIPSIS);
    // Newlines collapsed → single line, no ellipsis (well under 80 chars).
    assert_eq!(prev2, "line1 line2 line3");

    // ASCII fallback ellipsis.
    let prev3 = build_args_preview(&raw, 10, ARGS_PREVIEW_ELLIPSIS_ASCII);
    assert!(prev3.ends_with("..."));
    assert_eq!(prev3.chars().count(), 13); // 10 + "..."
}

#[test]
fn mark_last_tool_result_finished_transitions_status() {
    let mut state = TuiState::new("p", "m");
    state.push_tool_result_started("shell", "{}");
    // Match a different name → no-op.
    assert!(!state.mark_last_tool_result_finished("other", true, 100, None));
    // Correct name → update.
    assert!(state.mark_last_tool_result_finished("shell", true, 234, Some("ok".to_string())));
    let idx = state.last_tool_result_index().expect("test: idx");
    match state.conversation_lines.get(idx).expect("test: idx valid") {
        ConversationLine::ToolResult {
            status,
            elapsed_ms,
            result,
            ..
        } => {
            assert_eq!(*status, ToolStatus::Done);
            assert_eq!(*elapsed_ms, Some(234));
            assert_eq!(result.as_deref(), Some("ok"));
        }
        other => panic!("test: expected ToolResult, got {other:?}"),
    }
}

#[test]
fn mark_last_tool_result_finished_error_status() {
    let mut state = TuiState::new("p", "m");
    state.push_tool_result_started("write", "{}");
    assert!(state.mark_last_tool_result_finished("write", false, 50, Some("oops".to_string())));
    match state.conversation_lines.last().expect("test: last line present") {
        ConversationLine::ToolResult { status, .. } => assert_eq!(*status, ToolStatus::Error),
        other => panic!("test: expected ToolResult, got {other:?}"),
    }
}

#[test]
fn toggle_last_tool_result_folded_flips_state() {
    let mut state = TuiState::new("p", "m");
    // No ToolResult yet → returns None.
    assert_eq!(state.toggle_last_tool_result_folded(), None);
    state.push_tool_result_started("shell", "{}");
    // Default folded=true → first toggle → expanded.
    assert_eq!(state.toggle_last_tool_result_folded(), Some(false));
    assert_eq!(state.toggle_last_tool_result_folded(), Some(true));
}

/// The compact rows of one call as the transcript draws it: the call is the
/// last of its turn, at `width` columns.
fn tool_rows_of(
    name: &str,
    args_full: &str,
    result: Option<&str>,
    status: ToolStatus,
    elapsed_ms: Option<u64>,
    folded: bool,
    (width, ascii): (u16, bool),
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'_>> = Vec::new();
    push_tool_run(
        &mut lines,
        &[ToolCallView {
            name,
            args_preview: "",
            args_full,
            result,
            status,
            elapsed_ms,
            folded,
        }],
        true,
        width,
        ascii,
    );
    lines
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .map(|span| ratatui::text::Span::styled(span.content.into_owned(), span.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[test]
fn render_folded_tool_card_shows_status_and_glyph() {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let card = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "shell".to_string(),
        args_preview: r#"command="ls""#.to_string(),
        args_full: r#"{"command":"ls"}"#.to_string(),
        result: None,
        status: ToolStatus::Running,
        elapsed_ms: None,
        folded: true,
    };
    render_conversation_line(&mut lines, &card, false);
    // While running the call is one row led by the animated spinner; there is
    // no verb and no follow-on summary row yet.
    assert_eq!(lines.len(), 1, "running folded card renders to 1 line");
    let rendered = line_to_plain(lines.first().expect("test: at least one line"));
    assert!(
        UNICODE_SPINNER_FRAMES
            .iter()
            .any(|frame| rendered.starts_with(&format!("{frame} "))),
        "row starts with the animated spinner: {rendered}"
    );
    assert!(
        rendered.contains(r#"shell command="ls""#),
        "shows the tool name and its key=value argument summary: {rendered}"
    );
    assert!(
        !rendered.contains("Running ") && !rendered.contains("Ran "),
        "the row carries no verb: {rendered}"
    );
    assert_eq!(span_fg(&lines, 0, 0), Some(super::super::status_style::active()));
}

#[test]
fn render_folded_tool_card_done_shows_compact_row_and_last_call_preview() {
    // Row grammar `<glyph> <name> <args>  <duration> · <metric>`; only the last
    // call of a turn adds its output preview rows.
    let args = r#"{"command":"ls"}"#;
    let card = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "shell".to_string(),
        args_preview: r#"command="ls""#.to_string(),
        args_full: args.to_string(),
        result: Some("a\nb\nc".to_string()),
        status: ToolStatus::Done,
        elapsed_ms: Some(234),
        folded: true,
    };
    let mut single: Vec<Line<'_>> = Vec::new();
    render_conversation_line(&mut single, &card, false);
    assert_eq!(
        single.len(),
        1,
        "a finished call that is not the last of its turn is one row"
    );

    let lines = tool_rows_of(
        "shell",
        args,
        Some("a\nb\nc"),
        ToolStatus::Done,
        Some(234),
        true,
        (120, false),
    );
    assert_eq!(lines.len(), 4, "last call of a turn renders row + 3 preview rows");
    let row = line_to_plain(lines.first().expect("test: row"));
    assert!(
        row.starts_with("\u{25CF} shell command=\"ls\""),
        "filled success dot, tool name, args: {row}"
    );
    assert!(
        row.contains("234ms \u{00B7} 3 lines"),
        "duration then line count: {row}"
    );
    assert!(
        !row.contains("Ran") && !row.contains("\u{2514}"),
        "no verb, no branch row: {row}"
    );
    assert_eq!(
        line_to_plain(lines.get(1).expect("test: preview line")),
        "    \u{2502} a"
    );
    assert_eq!(
        line_to_plain(lines.get(2).expect("test: preview line")),
        "    \u{2502} b"
    );
    assert_eq!(
        line_to_plain(lines.get(3).expect("test: preview line")),
        "    \u{2502} c"
    );
    assert_eq!(span_fg(&lines, 0, 0), Some(super::super::status_style::success()));
    assert_eq!(span_fg(&lines, 1, 0), Some(Color::DarkGray));
}

#[test]
fn folded_tool_card_preview_preserves_indent_and_shows_hidden_line_count() {
    let result = [
        "    let value = \"\u{ac00}\u{ac01}\u{ac02}\u{ac03}\u{ac04}\u{ac05}\u{ac06}\u{ac07}\";",
        "        println!(\"still indented\");",
        "    done();",
        "extra hidden line one",
        "extra hidden line two",
    ]
    .join("\n");

    let lines = tool_rows_of(
        "shell",
        r#"{"command":"cargo test"}"#,
        Some(&result),
        ToolStatus::Done,
        Some(50),
        true,
        (40, false),
    );

    let first_preview = line_to_plain(lines.get(1).expect("first preview line"));
    assert!(
        first_preview.starts_with("    \u{2502}     let value"),
        "folded preview should preserve original code indentation: {first_preview:?}"
    );
    assert!(
        UnicodeWidthStr::width(first_preview.as_str()) <= 40,
        "folded preview should be width-bounded, not char-count bounded: {first_preview:?}"
    );
    let hidden = line_to_plain(lines.get(4).expect("hidden line count"));
    assert!(hidden.contains("+2 lines"), "hidden line count missing: {hidden:?}");
    assert_eq!(lines.len(), 5, "row + 3 preview rows + hidden count");
}

#[test]
fn render_folded_tool_card_error_shows_reason_and_red_marker() {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let card = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "file_write".to_string(),
        args_preview: "path=src/lib.rs, bytes=3B".to_string(),
        args_full: r#"{"path":"src/lib.rs","content":"abc"}"#.to_string(),
        result: Some("permission denied\nstack trace".to_string()),
        status: ToolStatus::Error,
        elapsed_ms: Some(50),
        folded: true,
    };
    render_conversation_line(&mut lines, &card, false);

    let header = line_to_plain(lines.first().expect("test: header"));

    assert!(
        header.starts_with("\u{2717} file_write path=src/lib.rs"),
        "failed row starts with the cross glyph, the tool and its path: {header}"
    );
    assert!(
        header.contains("50ms \u{00B7} failed"),
        "failed row carries the duration and the failed marker: {header}"
    );
    assert!(!header.contains("Failed "), "the Failed verb is gone: {header}");
    assert_eq!(span_fg(&lines, 0, 0), Some(super::super::status_style::failure()));
    assert_eq!(lines.len(), 3, "failed row + two error preview rows");
    assert_eq!(
        line_to_plain(lines.get(1).expect("error preview first line")),
        "    \u{2502} permission denied",
        "folded error cards should preview the error body"
    );
    assert_eq!(
        line_to_plain(lines.get(2).expect("error preview second line")),
        "    \u{2502} stack trace",
        "folded error cards should preview follow-up error lines"
    );
    assert_eq!(
        span_fg(&lines, 1, 1),
        Some(super::super::status_style::failure()),
        "error text is failure color"
    );
}

#[test]
fn render_expanded_tool_card_shows_args_and_result() {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let card = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "shell".to_string(),
        args_preview: "ls".to_string(),
        args_full: "{\"command\":\"ls -la /tmp\"}".to_string(),
        result: Some("total 24\ndrwxrwxrwt".to_string()),
        status: ToolStatus::Done,
        elapsed_ms: Some(234),
        folded: false,
    };
    render_conversation_line(&mut lines, &card, false);
    // Expanded: the compact header, then the output in a `│` gutter.
    assert_eq!(lines.len(), 3, "expanded card line count: {}", lines.len());
    let header = line_to_plain(lines.first().expect("test: header"));
    assert!(
        header.starts_with("\u{25CF} shell command=\"ls -la /tmp\""),
        "compact header with readable args: {header}"
    );
    assert!(header.contains("234ms \u{00B7} 2 lines"), "header metrics: {header}");
    assert!(!header.contains("Ran"), "the Ran verb is gone: {header}");
    assert_eq!(line_to_plain(lines.get(1).expect("test: row")), "    \u{2502} total 24");
    assert_eq!(
        line_to_plain(lines.get(2).expect("test: row")),
        "    \u{2502} drwxrwxrwt"
    );
}

#[test]
fn expanded_tool_output_truncates_long_body() {
    let output = (0..60).map(|idx| format!("line {idx}")).collect::<Vec<_>>().join("\n");
    let lines = tool_rows_of(
        "shell",
        r#"{"command":"generate"}"#,
        Some(&output),
        ToolStatus::Done,
        Some(10),
        false,
        (120, false),
    );
    let rendered = lines.iter().map(line_to_plain).collect::<Vec<_>>().join("\n");

    assert!(
        rendered.contains("\u{2026} +20 lines \u{00B7} Ctrl+O for the full transcript"),
        "long output has a hidden-line summary pointing at the verbose transcript: {rendered}"
    );
    assert_eq!(lines.len(), 1 + 40 + 1, "header + 40 body rows + the summary row");
    assert!(rendered.contains("\u{2502} line 39") && !rendered.contains("line 40"));
}

#[test]
fn render_file_edit_diff_card_uses_colored_spans() {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let diff = "Applied 1 replacement in src/lib.rs\n\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n context\n";
    let card = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "file_edit".to_string(),
        args_preview: "path=src/lib.rs".to_string(),
        args_full: r#"{"path":"src/lib.rs"}"#.to_string(),
        result: Some(diff.to_string()),
        status: ToolStatus::Done,
        elapsed_ms: Some(42),
        folded: false,
    };

    render_conversation_line(&mut lines, &card, false);

    let rendered = lines.iter().map(line_to_plain).collect::<Vec<_>>().join("\n");
    assert!(rendered.contains("@@ -1,2 +1,2 @@"), "hunk visible: {rendered}");
    assert!(rendered.contains("-old"), "deletion visible: {rendered}");
    assert!(rendered.contains("+new"), "addition visible: {rendered}");
    assert_eq!(span_fg_for_content(&lines, "-old"), Some(Color::Red));
    assert_eq!(span_fg_for_content(&lines, "+new"), Some(Color::Green));
    assert_eq!(span_fg_for_content(&lines, "@@ -1,2 +1,2 @@"), Some(Color::Cyan));
}

#[test]
fn render_folded_file_write_row_shows_change_counts_and_expanded_diff_keeps_color() {
    let diff = "Written 5 bytes to new.txt\n\n--- /dev/null\n+++ b/new.txt\n@@ new file preview: first 40 lines @@\n   1 | hello\n";
    let args = r#"{"path":"new.txt","content":"hello"}"#;

    // Folded: one row `path=…  <duration> · +N lines` (a zero side is
    // omitted), and no diff body under it.
    let folded = tool_rows_of(
        "file_write",
        args,
        Some(diff),
        ToolStatus::Done,
        Some(10),
        true,
        (120, false),
    );
    assert_eq!(folded.len(), 1, "a file write is one row, no diff preview: {folded:?}");
    let row = line_to_plain(folded.first().expect("test: row"));
    assert!(row.starts_with("\u{25CF} file_write path=new.txt"), "row head: {row}");
    assert!(
        row.contains("10ms \u{00B7} +1 line"),
        "duration then change summary: {row}"
    );
    assert!(!row.contains("\u{2212}0"), "the zero removed side is omitted: {row}");

    // Expanded: the body keeps the highlighted diff headers.
    let expanded = tool_rows_of(
        "file_write",
        args,
        Some(diff),
        ToolStatus::Done,
        Some(10),
        false,
        (120, false),
    );
    assert_eq!(
        span_fg_for_content(&expanded, "--- /dev/null"),
        Some(Color::Gray),
        "file header should be highlighted"
    );
    assert_eq!(
        span_fg_for_content(&expanded, "+++ b/new.txt"),
        Some(Color::Gray),
        "new file header should be highlighted"
    );
}

#[test]
fn render_tool_row_glyphs_and_colors_per_status() {
    // ● done (green), ✗ failed (red), ! cancelled (yellow), spinner while
    // running (cyan); ASCII keeps one plain glyph per state.
    for (status, glyph, ascii_glyph, color) in [
        (ToolStatus::Done, "\u{25CF}", "o", super::super::status_style::success()),
        (
            ToolStatus::Error,
            "\u{2717}",
            "x",
            super::super::status_style::failure(),
        ),
        (ToolStatus::Cancelled, "!", "!", super::super::status_style::attention()),
    ] {
        for (ascii, expected) in [(false, glyph), (true, ascii_glyph)] {
            let lines = tool_rows_of("shell", "{}", Some("result"), status, Some(4), true, (120, ascii));
            let head = line_to_plain(lines.first().expect("test: row"));
            assert!(
                head.starts_with(&format!("{expected} shell")),
                "{status:?} ascii={ascii}: {head}"
            );
            assert_eq!(span_fg(&lines, 0, 0), Some(color), "{status:?} ascii={ascii}");
        }
    }
    for ascii in [false, true] {
        let lines = tool_rows_of("shell", "{}", None, ToolStatus::Running, None, true, (120, ascii));
        let head = line_to_plain(lines.first().expect("test: row"));
        let frames: &[&str] = if ascii {
            &ASCII_SPINNER_FRAMES
        } else {
            &UNICODE_SPINNER_FRAMES
        };
        assert!(
            frames.iter().any(|frame| head.starts_with(&format!("{frame} shell"))),
            "running ascii={ascii}: {head}"
        );
        assert_eq!(span_fg(&lines, 0, 0), Some(super::super::status_style::active()));
    }
}

#[test]
fn execution_status_colors_match_in_folded_and_expanded_rows() {
    for folded in [true, false] {
        for (status, color) in [
            (ToolStatus::Running, super::super::status_style::active()),
            (ToolStatus::Done, super::super::status_style::success()),
            (ToolStatus::Error, super::super::status_style::failure()),
            (ToolStatus::Cancelled, super::super::status_style::attention()),
        ] {
            let lines = tool_rows_of("shell", "{}", Some("result"), status, Some(4), folded, (120, false));
            assert_eq!(span_fg(&lines, 0, 0), Some(color), "{status:?} folded={folded}");
        }
    }
}

#[test]
fn nonzero_exit_and_wrapper_lines_show_on_the_row() {
    let result = "Process started: true\nboom\nProcess exited with code 2\nOutput complete: true";
    let lines = tool_rows_of(
        "shell",
        r#"{"command":"false"}"#,
        Some(result),
        ToolStatus::Done,
        Some(120),
        true,
        (120, false),
    );
    let row = line_to_plain(lines.first().expect("test: row"));
    assert!(row.contains("1 line"), "wrapper and exit lines are not counted: {row}");
    assert!(row.contains("exit 2"), "a non-zero exit shows as `exit N`: {row}");
}

#[test]
fn tool_args_formatter_known_tools_are_readable() {
    assert_eq!(
        build_tool_args_preview(
            "file_read",
            r#"{"path":"src/chat/tui.rs","max_bytes":200}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "path=src/chat/tui.rs, limit=200"
    );
    assert_eq!(
        build_tool_args_preview(
            "file_write",
            r#"{"path":"src/lib.rs","content":"hello"}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "path=src/lib.rs"
    );
    assert_eq!(
        build_tool_args_preview(
            "shell",
            r#"{"command":"cargo test -p openprx","cwd":"/opt/worker/code/prx"}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "command=\"cargo test -p openprx\", cwd=/opt/worker/code/prx"
    );
    assert_eq!(
        build_tool_args_preview(
            "sessions_spawn",
            r#"{"task":"Audit session UX","model":"kimi-2.6","agent":"reviewer"}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "task=\"Audit session UX\", agent=reviewer, model=kimi-2.6"
    );
    assert_eq!(
        build_tool_args_preview(
            "managed_session",
            r#"{"action":"shell","command":"for i in 1 2 3; do echo ok; sleep 1; done"}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "action=shell, command=\"for i in 1 2 3; do echo ok; sleep 1; done\""
    );
    assert_eq!(
        build_tool_args_preview(
            "web_fetch",
            r#"{"url":"https://example.com/docs","max_chars":1200}"#,
            ARGS_PREVIEW_MAX_CHARS,
            ARGS_PREVIEW_ELLIPSIS
        ),
        "url=https://example.com/docs, limit=1200"
    );
}

#[test]
fn tool_args_formatter_unknown_uses_key_value_summary_and_clamps() {
    let raw = r#"{"z":2,"nested":{"long":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}}"#;
    let preview = build_tool_args_preview("custom_tool", raw, 40, ARGS_PREVIEW_ELLIPSIS);
    assert_eq!(
        preview, "nested={\u{2026}}, z=2",
        "unknown tools get a key=value summary"
    );
    assert!(!preview.contains('\n'), "single-line fallback: {preview}");

    let clamped = build_tool_args_preview("custom_tool", raw, 10, ARGS_PREVIEW_ELLIPSIS);
    assert!(clamped.ends_with(ARGS_PREVIEW_ELLIPSIS), "clamped fallback: {clamped}");
    assert!(
        clamped.chars().count() <= 11,
        "clamped to the limit plus the ellipsis: {clamped}"
    );
}

#[test]
fn tool_args_formatter_malformed_json_does_not_panic() {
    let preview = build_tool_args_preview("file_read", "{not valid json", 20, ARGS_PREVIEW_ELLIPSIS_ASCII);

    assert_eq!(preview, "{not valid json");
}

#[test]
fn total_content_lines_counts_folded_vs_expanded() {
    // Claude-Code style cards only differ in row count *after* the tool
    // has finished — while running, both folded and expanded views show
    // just the bullet header. Mark the result done first so the folded
    // view gets its `⎿ Done` summary and the expanded view gets the body.
    let mut state = TuiState::new("p", "m");
    state.push_tool_result_started("shell", "x");
    state.mark_last_tool_result_finished("shell", true, 12, Some("line1\nline2\nline3".to_string()));
    // rows as the production renderer draws them
    let rendered_rows = |state: &TuiState| {
        let mut lines: Vec<Line<'_>> = Vec::new();
        for line in &state.conversation_lines {
            render_conversation_line(&mut lines, line, false);
        }
        lines.len()
    };
    let folded_total = rendered_rows(&state);
    state.toggle_last_tool_result_folded();
    let expanded_total = rendered_rows(&state);
    assert!(
        expanded_total > folded_total,
        "expanded card takes more rows: {expanded_total} vs {folded_total}"
    );
}

#[test]
fn typed_status_notices_are_colored_but_ordinary_prose_is_not_classified() {
    let cancelled = ConversationLine::system_notice("(cancelled)".into());
    let mut lines = Vec::new();
    render_conversation_line(&mut lines, &cancelled, false);
    assert_eq!(span_fg(&lines, 0, 0), Some(super::super::status_style::attention()));
    assert!(matches!(
        ConversationLine::system_notice("Error: quoted fixture prose".into()),
        ConversationLine::System { .. }
    ));
    for (label, color) in [
        ("running", super::super::status_style::active()),
        ("completed", super::super::status_style::success()),
        ("failed", super::super::status_style::failure()),
        ("cancelled", super::super::status_style::attention()),
        ("needs-input", super::super::status_style::attention()),
        ("awaiting-commit", super::super::status_style::attention()),
    ] {
        assert_eq!(super::super::status_style::session_color(label), color);
    }
}

#[test]
fn expanded_shell_result_shows_stdout_then_stderr_only_when_present_and_no_envelope() {
    let clean =
        "Process exited with code 0\nProcess started: true\nOutput complete: true\nstdout:\nhello\nworld\nstderr:\n";
    let rows = tool_rows_of(
        "shell",
        r#"{"command":"echo hello"}"#,
        Some(clean),
        ToolStatus::Done,
        Some(12),
        false,
        (120, false),
    );
    let text: Vec<String> = rows.iter().map(line_to_plain).collect();
    assert_eq!(
        text.get(1..).unwrap_or_default(),
        ["    \u{2502} hello".to_string(), "    \u{2502} world".to_string()],
        "only the output: no envelope lines and no empty stderr section: {text:?}"
    );
    assert!(
        text.first().is_some_and(|row| row.contains("2 lines")),
        "the row counts output lines only: {text:?}"
    );

    let noisy =
        "Process exited with code 3\nProcess started: true\nOutput complete: true\nstdout:\nout\nstderr:\nboom\n";
    let rows = tool_rows_of(
        "shell",
        r#"{"command":"make"}"#,
        Some(noisy),
        ToolStatus::Done,
        Some(12),
        false,
        (120, false),
    );
    let text: Vec<String> = rows.iter().map(line_to_plain).collect();
    assert_eq!(
        text.get(1..).unwrap_or_default(),
        [
            "    \u{2502} out".to_string(),
            "    \u{2502} stderr:".to_string(),
            "    \u{2502} boom".to_string()
        ],
        "stderr is labelled and shown only when it has content: {text:?}"
    );
    assert!(
        text.first().is_some_and(|row| row.contains("exit 3")),
        "the exit code stays on the row: {text:?}"
    );
}

#[test]
fn transcript_viewer_uses_the_same_process_body_as_the_expanded_row() {
    let result = "Process exited with code 0\nProcess started: true\nOutput complete: true\nstdout:\nhello\nstderr:\n";
    let tool = ConversationLine::ToolResult {
        tool_call_id: None,
        tool_name: "shell".to_string(),
        args_preview: String::new(),
        args_full: r#"{"command":"echo hello"}"#.to_string(),
        result: Some(result.to_string()),
        status: ToolStatus::Done,
        elapsed_ms: Some(5),
        folded: true,
    };

    let view = build_transcript_view("demo", &[tool], 0);

    assert!(
        view.lines.iter().any(|line| line.contains("\u{2502} hello")),
        "{:?}",
        view.lines
    );
    assert!(
        view.lines.iter().all(|line| !line.contains("Process started")
            && !line.contains("Output complete")
            && !line.contains("stderr:")),
        "no envelope in the viewer: {:?}",
        view.lines
    );
}
