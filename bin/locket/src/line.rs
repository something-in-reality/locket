//! [`Line`]: a line a command writes, its [`Mark`] in its colour and its text.

use std::fmt;

use anstyle::{AnsiColor, Style};

/// What a line says of its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// `+`, green: new.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `±`, yellow: replaced.
    Replace,
    /// `-`, red: removed.
    Remove,
    /// `=`, dimmed: unchanged.
    Same,
    /// `✓`, green: done.
    Done,
    /// `…`, dimmed: in progress.
    Working,
    /// `✗`, red: failed.
    Failed,
    /// `○`, dimmed: does not answer.
    Silent,
    /// `!`, yellow: a note, which changes nothing.
    Note,
}

impl Mark {
    /// Returns the mark's symbol and style.
    fn glyph(self) -> (char, Style) {
        let (green, yellow, red) = (AnsiColor::Green, AnsiColor::Yellow, AnsiColor::Red);
        match self {
            Mark::New => ('+', green.on_default()),
            Mark::Change => ('~', yellow.on_default()),
            Mark::Replace => ('±', yellow.on_default()),
            Mark::Remove => ('-', red.on_default()),
            Mark::Same => ('=', Style::new().dimmed()),
            Mark::Done => ('✓', green.on_default()),
            Mark::Working => ('…', Style::new().dimmed()),
            Mark::Failed => ('✗', red.on_default()),
            Mark::Silent => ('○', Style::new().dimmed()),
            Mark::Note => ('!', yellow.on_default()),
        }
    }
}

/// A line a command writes: a [`Mark`], one symbol in its colour, and its text. `anstream`
/// writes the colour, and strips it where the stream is no terminal or `NO_COLOR` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// What the line says of its subject.
    pub(crate) mark: Mark,
    /// The subject and what is said of it.
    pub(crate) text: String,
}

impl Line {
    /// Returns the line of `mark` and `text`.
    pub(crate) fn new(mark: Mark, text: impl Into<String>) -> Line {
        Line {
            mark,
            text: text.into(),
        }
    }
}

impl fmt::Display for Line {
    /// Writes the mark in its style, a space and the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (glyph, style) = self.mark.glyph();
        write!(f, "{style}{glyph}{style:#} {}", self.text)
    }
}

/// Returns `<count> <noun>`, the noun agreeing in number.
#[must_use]
pub(crate) fn counted(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}
