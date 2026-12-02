//! The terminal screen a PTY session's output leaves behind.
//!
//! The ratatui path redraws by difference: a cell that already holds the
//! same character and style is skipped with a cursor move instead of being
//! written again. Text in the default style therefore reaches the PTY with
//! its blank cells left out (`Turns:        0` arrives as `Turns:` and `0`
//! with a cursor move between them), so a raw-stream match cannot see it.
//! This model replays the stream into a fixed-size virtual terminal so a wait
//! can also match the text the user actually sees.
//!
//! The same redraw by difference writes a text again whenever it moves to
//! another row (a line inserted above it pushes it down), so the raw stream
//! can carry a text twice although the terminal shows it once. A watched
//! text is therefore counted on every frame the user is shown: after each
//! frame's last cell, marked by the cursor show or hide every ratatui draw
//! ends with.

/// Rows and columns of the PTY window every session is given.
const ROWS: u16 = 40;
const COLS: u16 = 120;

/// The cursor show and hide sequences that end every ratatui frame.
#[cfg(feature = "terminal-tui")]
const FRAME_ENDS: [&[u8]; 2] = [b"\x1b[?25h", b"\x1b[?25l"];
#[cfg(feature = "terminal-tui")]
const FRAME_END_LEN: usize = 6;

/// A virtual terminal fed with everything the session wrote.
pub(super) struct Screen {
    #[cfg(feature = "terminal-tui")]
    parser: vt100::Parser,
    /// The last bytes processed, so a frame end split across reads is seen.
    #[cfg(feature = "terminal-tui")]
    recent: Vec<u8>,
    /// Watched texts with the most times each was on one frame.
    watched: Vec<(String, usize)>,
}

impl Screen {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(feature = "terminal-tui")]
            parser: vt100::Parser::new(ROWS, COLS, 0),
            #[cfg(feature = "terminal-tui")]
            recent: Vec::with_capacity(FRAME_END_LEN),
            watched: Vec::new(),
        }
    }

    /// Apply bytes read from the PTY, counting the watched texts after
    /// every frame end among them.
    #[cfg_attr(not(feature = "terminal-tui"), allow(clippy::unused_self))]
    pub(super) fn process(&mut self, bytes: &[u8]) {
        #[cfg(feature = "terminal-tui")]
        {
            let mut start = 0;
            for (index, &byte) in bytes.iter().enumerate() {
                if self.recent.len() == FRAME_END_LEN {
                    self.recent.remove(0);
                }
                self.recent.push(byte);
                if FRAME_ENDS.contains(&self.recent.as_slice()) {
                    self.parser.process(&bytes[start..=index]);
                    start = index + 1;
                    self.count_watched();
                }
            }
            self.parser.process(&bytes[start..]);
        }
        #[cfg(not(feature = "terminal-tui"))]
        let _ = (bytes, ROWS, COLS);
    }

    /// Count `text` on every frame from now on.
    pub(super) fn watch(&mut self, text: &str) {
        self.watched.push((text.to_owned(), 0));
    }

    /// The most times `text` was on one frame since [`Self::watch`]; zero
    /// when it is not watched or no frame showed it.
    pub(super) fn most_at_once(&self, text: &str) -> usize {
        self.watched
            .iter()
            .find(|(watched, _)| watched == text)
            .map_or(0, |(_, most)| *most)
    }

    #[cfg(feature = "terminal-tui")]
    fn count_watched(&mut self) {
        if self.watched.is_empty() {
            return;
        }
        let contents = self.parser.screen().contents();
        for (text, most) in &mut self.watched {
            *most = (*most).max(contents.matches(text.as_str()).count());
        }
    }

    /// The visible screen as text, one line per row, trailing blanks trimmed.
    /// Empty when the terminal model is not built (no `terminal-tui`).
    #[cfg_attr(not(feature = "terminal-tui"), allow(clippy::unused_self))]
    pub(super) fn contents(&self) -> String {
        #[cfg(feature = "terminal-tui")]
        return self.parser.screen().contents();
        #[cfg(not(feature = "terminal-tui"))]
        String::new()
    }
}
