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

    assert!(typed.is_empty(), "nothing is taken back");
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

    assert!(typed.is_empty());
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

    assert!(take_back_typed_run(&mut run, at(base, 2), &mirror, &dispatcher).is_empty());
    assert_eq!(mirror.lock().input.text(), "a");
}
