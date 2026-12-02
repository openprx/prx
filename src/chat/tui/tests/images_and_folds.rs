#![cfg(test)]

use super::*;
use crate::chat::attachments::PreparedImage;
use crate::chat::image_input_check::{RefusedInputReturn, refusal_notice, return_refused_input};

fn shot() -> PreparedImage {
    PreparedImage {
        display_name: "shot.png".to_string(),
        dimensions: Some((4, 3)),
        stored_path: "/state/chat-attachments/run/abc-shot.png".to_string(),
    }
}

/// `text` submitted with Enter, as the key table does: the draft goes into the
/// input history with its chips.
fn submit(input: &mut TuiInput) -> String {
    match input.handle_key(key(KeyCode::Enter)) {
        InputOutcome::Submitted(text) => text,
        other => panic!("test: expected a submission, got {other:?}"),
    }
}

#[test]
fn image_chip_owns_its_trailing_space_and_one_backspace_removes_it() {
    let mut input = TuiInput::new();
    input.insert_image_chips(&[shot()]);

    assert_eq!(
        input.display_lines(),
        vec!["[Image #1 shot.png 4x3] ".to_string()],
        "the chip shows its label and one trailing space"
    );
    assert_eq!(
        input.text(),
        "[Image #1 shot.png 4x3] [IMAGE:/state/chat-attachments/run/abc-shot.png] ",
        "the chip expands to the label, the live marker and that space"
    );

    input.handle_key(key(KeyCode::Backspace));

    assert_eq!(input.text(), "", "one Backspace removes the chip and its space");
    assert_eq!(input.display_lines(), vec![String::new()]);
    assert!(
        !input.text().contains("[IMAGE:"),
        "no marker is left behind in the draft"
    );
}

#[test]
fn backspace_after_text_typed_behind_an_image_chip_removes_only_the_character() {
    let mut input = TuiInput::new();
    input.insert_image_chips(&[shot()]);
    for ch in "ab".chars() {
        input.handle_key(key(KeyCode::Char(ch)));
    }

    input.handle_key(key(KeyCode::Backspace));

    assert_eq!(input.display_lines(), vec!["[Image #1 shot.png 4x3] a".to_string()]);
    assert!(input.text().contains("[IMAGE:"), "the chip stays");
}

#[test]
fn sent_message_fold_counts_the_whole_message_for_a_paste_ending_in_a_newline_plus_typed_text() {
    let mut input = TuiInput::new();
    let pasted: String = (1..=14).map(|n| format!("line {n}\n")).collect();
    input.paste(&pasted);
    for ch in "end".chars() {
        input.handle_key(key(KeyCode::Char(ch)));
    }
    let sent = submit(&mut input);
    assert_eq!(sent, format!("{pasted}end"), "the chip expands to the whole paste");

    let mut lines: Vec<Line<'_>> = Vec::new();
    let message = ConversationLine::User { content: sent.clone() };
    render_conversation_line(&mut lines, &message, false);

    let rows: Vec<String> = lines.iter().map(line_to_plain).collect();
    assert_eq!(rows.first().map(String::as_str), Some("> line 1"));
    let chars = sent.chars().count();
    // 14 pasted lines (the trailing newline opens no row) + the typed `end` = 15
    // rows, 8 shown, 7 hidden.
    let expected =
        format!("  \u{2026} 7 more lines \u{00B7} 15 lines, {chars} chars total \u{00B7} Ctrl+O for full transcript");
    assert!(
        rows.iter().any(|row| *row == expected),
        "fold row counts the whole message: expected `{expected}` in {rows:?}"
    );
    assert_eq!(rows.len(), 1 + 7 + 1 + 1, "8 kept rows, the fold row and the blank row");
}

#[test]
fn sent_message_fold_row_in_ascii_uses_plain_marks() {
    let sent: String = (1..=13).map(|n| format!("row {n}\n")).collect();
    let mut lines: Vec<Line<'_>> = Vec::new();
    let message = ConversationLine::User { content: sent.clone() };
    render_conversation_line(&mut lines, &message, true);

    let rows: Vec<String> = lines.iter().map(line_to_plain).collect();
    let chars = sent.chars().count();
    assert!(
        rows.iter()
            .any(|row| *row
                == format!("  ... 5 more lines - 13 lines, {chars} chars total - Ctrl+O for full transcript")),
        "{rows:?}"
    );
}

#[test]
fn refused_image_message_comes_back_with_its_chips_and_leaves_no_user_row() {
    let mirror = parking_lot::Mutex::new(TuiState::new("p", "text-only-model"));
    let (dispatcher, mut action_rx) = crate::chat::dispatcher::ChatDispatcher::new();
    let sent = {
        let mut guard = mirror.lock();
        guard.input.insert_image_chips(&[shot()]);
        for ch in "what is this".chars() {
            guard.input.handle_key(key(KeyCode::Char(ch)));
        }
        submit(&mut guard.input)
    };
    assert!(mirror.lock().input.is_empty(), "Enter cleared the box");

    let returned = return_refused_input(&sent, true, &mirror, &dispatcher);

    assert_eq!(returned, RefusedInputReturn::InputBox);
    let guard = mirror.lock();
    assert_eq!(
        guard.input.display_lines(),
        vec!["[Image #1 shot.png 4x3] what is this".to_string()],
        "the draft comes back with its image chip as a chip"
    );
    assert_eq!(
        guard.input.text(),
        sent,
        "and expands to the very text that was refused"
    );
    assert!(
        guard
            .conversation_lines
            .iter()
            .all(|line| !matches!(line, ConversationLine::User { .. })),
        "a refused message leaves no user row: {:?}",
        guard.conversation_lines
    );
    assert_eq!(guard.turn_count, 0, "and counts as no turn");
    match action_rx.try_recv().expect("the reducer's copy is restored too") {
        crate::chat::action::Action::UnsentInputRestored(text) => assert_eq!(text, sent),
        other => panic!("test: expected UnsentInputRestored, got {other:?}"),
    }
}

#[test]
fn refused_image_message_goes_to_the_history_when_the_user_is_typing_another_draft() {
    let mirror = parking_lot::Mutex::new(TuiState::new("p", "text-only-model"));
    let (dispatcher, _action_rx) = crate::chat::dispatcher::ChatDispatcher::new();
    let sent = {
        let mut guard = mirror.lock();
        guard.input.insert_image_chips(&[shot()]);
        let sent = submit(&mut guard.input);
        for ch in "next".chars() {
            guard.input.handle_key(key(KeyCode::Char(ch)));
        }
        sent
    };

    let returned = return_refused_input(&sent, true, &mirror, &dispatcher);

    assert_eq!(returned, RefusedInputReturn::History);
    let mut guard = mirror.lock();
    assert_eq!(guard.input.text(), "next", "the draft being typed is left alone");
    assert!(
        guard.input.history_prev(),
        "the refused message is one history key away"
    );
    assert_eq!(
        guard.input.display_lines(),
        vec!["[Image #1 shot.png 4x3] ".to_string()],
        "and comes back with its chip"
    );
}

#[test]
fn refusal_returns_nowhere_without_an_input_box() {
    let mirror = parking_lot::Mutex::new(TuiState::new("p", "m"));
    let (dispatcher, _action_rx) = crate::chat::dispatcher::ChatDispatcher::new();
    assert_eq!(
        return_refused_input("hello", false, &mirror, &dispatcher),
        RefusedInputReturn::Nowhere
    );
    assert!(mirror.lock().input.is_empty());
}

#[test]
fn refusal_notice_names_the_short_model_and_how_to_go_on() {
    let next = "remove the image (Backspace on the chip) or switch model with /model.";
    assert_eq!(
        refusal_notice("vendor/small-model", RefusedInputReturn::InputBox),
        format!("Not sent: small-model cannot read images. Your message is back in the input; {next}")
    );
    assert_eq!(
        refusal_notice("small-model", RefusedInputReturn::History),
        format!("Not sent: small-model cannot read images. Your message is in the input history (Ctrl+P); {next}")
    );
    assert_eq!(
        refusal_notice("small-model", RefusedInputReturn::Nowhere),
        format!("Not sent: small-model cannot read images; {next}")
    );
}

#[test]
fn help_says_ctrl_p_and_ctrl_n_recall_history_and_the_arrows_do_not() {
    let help = key_help_text();
    assert!(
        help.contains("Ctrl+P / Ctrl+N")
            && help.contains("input history: previous / next sent message, with its paste chips")
            && help.contains("do not recall history"),
        "the history row of /help: {help}"
    );
}
