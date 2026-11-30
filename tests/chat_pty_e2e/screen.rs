//! The terminal screen a PTY session's output leaves behind.
//!
//! The ratatui path redraws by difference: a cell that already holds the
//! same character and style is skipped with a cursor move instead of being
//! written again. Text in the default style therefore reaches the PTY with
//! its blank cells left out (`Turns:        0` arrives as `Turns:` and `0`
//! with a cursor move between them), so a raw-stream match cannot see it.
//! This model replays the stream into a fixed-size virtual terminal so a wait
//! can also match the text the user actually sees.

/// Rows and columns of the PTY window every session is given.
const ROWS: u16 = 40;
const COLS: u16 = 120;

/// A virtual terminal fed with everything the session wrote.
pub(super) struct Screen {
    #[cfg(feature = "terminal-tui")]
    parser: vt100::Parser,
}

impl Screen {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(feature = "terminal-tui")]
            parser: vt100::Parser::new(ROWS, COLS, 0),
        }
    }

    /// Apply bytes read from the PTY.
    #[cfg_attr(not(feature = "terminal-tui"), allow(clippy::unused_self))]
    pub(super) fn process(&mut self, bytes: &[u8]) {
        #[cfg(feature = "terminal-tui")]
        self.parser.process(bytes);
        #[cfg(not(feature = "terminal-tui"))]
        let _ = (bytes, ROWS, COLS);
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
