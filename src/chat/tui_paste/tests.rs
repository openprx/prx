#![cfg(test)]
//! The take-back of characters typed just before a key burst: the timing is
//! injected through the instants, so nothing here waits.

use super::*;
use std::sync::Arc;

fn at(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mirror_with(text: &str) -> Arc<parking_lot::Mutex<super::super::tui::TuiState>> {
    let mirror = Arc::new(parking_lot::Mutex::new(super::super::tui::TuiState::new("p", "m")));
    mirror.lock().input.set_text(text);
    mirror
}

#[test]
fn characters_typed_within_ten_ms_of_the_burst_are_taken_back_into_its_paste() {
    let base = Instant::now();
    let mut run = TypedRun::default();
    run.note('a', at(base, 0));
    run.note('b', at(base, 5));
    run.note('c', at(base, 9));
    let mirror = mirror_with("abc");
    let (dispatcher, mut action_rx) = super::super::dispatcher::ChatDispatcher::new();

    // The burst starts 6 ms after the last typed character.
    let typed = take_back_typed_run(&mut run, at(base, 15), &mirror, &dispatcher);

    assert_eq!(typed, "abc", "the run joins the paste");
    assert!(mirror.lock().input.is_empty(), "and leaves the draft");
    let mut backspaces = 0;
    while let Ok(action) = action_rx.try_recv() {
        match action {
            crate::chat::action::Action::KeyPressed(key) if key.code == KeyCode::Backspace => backspaces += 1,
            other => panic!("test: unexpected action {other:?}"),
        }
    }
    assert_eq!(
        backspaces, 3,
        "the reducer's input copy gets one Backspace per character"
    );
}

#[test]
fn characters_typed_more_than_ten_ms_before_the_burst_stay_typed() {
    let base = Instant::now();
    let mut run = TypedRun::default();
    run.note('a', at(base, 0));
    run.note('b', at(base, 5));
    let mirror = mirror_with("ab");
    let (dispatcher, mut action_rx) = super::super::dispatcher::ChatDispatcher::new();

    // 11 ms after the last typed character: too slow to be the same burst.
    let typed = take_back_typed_run(&mut run, at(base, 16), &mirror, &dispatcher);

    assert_eq!(typed, "", "nothing is taken back");
    assert_eq!(mirror.lock().input.text(), "ab", "the typed text stays");
    assert!(action_rx.try_recv().is_err(), "and no Backspace is sent");
}

#[test]
fn a_pause_inside_the_typed_run_starts_it_again() {
    let base = Instant::now();
    let mut run = TypedRun::default();
    run.note('x', at(base, 0));
    run.note('y', at(base, 20)); // 20 ms after `x`: a new run
    run.note('z', at(base, 25));
    let mirror = mirror_with("xyz");
    let (dispatcher, _action_rx) = super::super::dispatcher::ChatDispatcher::new();

    let typed = take_back_typed_run(&mut run, at(base, 30), &mirror, &dispatcher);

    assert_eq!(typed, "yz", "only the characters since the pause join the burst");
    assert_eq!(mirror.lock().input.text(), "x");
}

#[test]
fn nothing_is_taken_back_when_the_draft_no_longer_ends_with_the_typed_run() {
    let base = Instant::now();
    let mut run = TypedRun::default();
    run.note('a', at(base, 0));
    run.note('b', at(base, 3));
    // The draft changed meanwhile (for example a history recall).
    let mirror = mirror_with("other");
    let (dispatcher, mut action_rx) = super::super::dispatcher::ChatDispatcher::new();

    let typed = take_back_typed_run(&mut run, at(base, 6), &mirror, &dispatcher);

    assert_eq!(typed, "");
    assert_eq!(mirror.lock().input.text(), "other", "the draft is left alone");
    assert!(action_rx.try_recv().is_err());
}

#[test]
fn another_key_ends_the_typed_run() {
    let base = Instant::now();
    let mut run = TypedRun::default();
    run.note('a', at(base, 0));
    run.clear();
    let mirror = mirror_with("a");
    let (dispatcher, _action_rx) = super::super::dispatcher::ChatDispatcher::new();

    assert_eq!(take_back_typed_run(&mut run, at(base, 2), &mirror, &dispatcher), "");
    assert_eq!(mirror.lock().input.text(), "a");
}

#[test]
fn pasted_slash_prefix_syncs_mirror_slash_menu_for_enter_and_tab_completion() {
    use crate::chat::tui::{KeyDispatch, TuiState, dispatch_global_key};

    let tmp = tempfile::tempdir().expect("test: tempdir");
    let mut attachments = super::super::attachments::AttachmentStore::new(tmp.path());

    // Case 1: burst/paste "/mc" -> mirror.slash_menu opens -> Enter submits "/mcp" (not "/mc")
    let mirror = Arc::new(parking_lot::Mutex::new(TuiState::new("p", "m")));
    let (dispatcher, mut action_rx) = super::super::dispatcher::ChatDispatcher::new();
    insert_pasted_text(
        "/mc".to_string(),
        &mirror,
        &dispatcher,
        &mut attachments,
        "test.paste_mcp_enter",
    );
    assert!(
        mirror.lock().slash_menu.is_some(),
        "pasting '/mc' must open slash_menu on the key mirror"
    );
    match action_rx.try_recv().expect("test: expected PasteReceived action") {
        crate::chat::action::Action::PasteReceived(pasted) => assert_eq!(pasted, "/mc"),
        other => panic!("test: unexpected action {other:?}"),
    }
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let dispatched = dispatch_global_key(enter, &mut mirror.lock());
    assert_eq!(
        dispatched,
        KeyDispatch::Submitted("/mcp".to_string()),
        "Enter after pasting '/mc' must complete and submit '/mcp'"
    );
    assert!(mirror.lock().slash_menu.is_none());

    // Case 2: burst/paste "/mc" -> Tab completes mirror.input to "/mcp" in sync
    let mirror_tab = Arc::new(parking_lot::Mutex::new(TuiState::new("p", "m")));
    let (dispatcher_tab, _rx_tab) = super::super::dispatcher::ChatDispatcher::new();
    insert_pasted_text(
        "/mc".to_string(),
        &mirror_tab,
        &dispatcher_tab,
        &mut attachments,
        "test.paste_mcp_tab",
    );
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(dispatch_global_key(tab, &mut mirror_tab.lock()), KeyDispatch::Consumed);
    assert_eq!(mirror_tab.lock().input.text(), "/mcp ");
    assert_eq!(
        dispatch_global_key(enter, &mut mirror_tab.lock()),
        KeyDispatch::Submitted("/mcp ".to_string())
    );

    // Case 3: take_back_typed_run after typed '/' closes slash_menu before burst paste re-opens it
    let base = Instant::now();
    let mut run = TypedRun::default();
    let mirror_burst = Arc::new(parking_lot::Mutex::new(TuiState::new("p", "m")));
    let (dispatcher_burst, _rx_burst) = super::super::dispatcher::ChatDispatcher::new();
    let slash_key = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
    assert_eq!(
        dispatch_global_key(slash_key, &mut mirror_burst.lock()),
        KeyDispatch::Consumed
    );
    assert!(mirror_burst.lock().slash_menu.is_some());
    run.note('/', at(base, 0));
    let taken = take_back_typed_run(&mut run, at(base, 4), &mirror_burst, &dispatcher_burst);
    assert_eq!(taken, "/");
    assert!(
        mirror_burst.lock().slash_menu.is_none(),
        "taking back typed '/' must clear stale slash_menu on mirror"
    );
    insert_pasted_text(
        format!("{taken}mc"),
        &mirror_burst,
        &dispatcher_burst,
        &mut attachments,
        "test.burst_join_mcp",
    );
    assert_eq!(
        dispatch_global_key(enter, &mut mirror_burst.lock()),
        KeyDispatch::Submitted("/mcp".to_string())
    );
}
