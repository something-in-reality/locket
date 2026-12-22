//! [`Line`]: one line of command output, in the forms cargo and rustc use.

use std::fmt;
use std::time::Duration;

use anstyle::{AnsiColor, Style};

/// The width a status verb is right-aligned to, as in cargo.
const VERB: usize = 12;

/// The kind of change a plan line shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// `+`, green: added.
    New,
    /// `~`, yellow: changed in place.
    Change,
    /// `±`, yellow: replaced.
    Replace,
    /// `-`, red: removed.
    Remove,
}

impl Mark {
    /// Returns the mark's symbol and style.
    fn glyph(self) -> (char, Style) {
        match self {
            Mark::New => ('+', AnsiColor::Green.on_default()),
            Mark::Change => ('~', AnsiColor::Yellow.on_default()),
            Mark::Replace => ('±', AnsiColor::Yellow.on_default()),
            Mark::Remove => ('-', AnsiColor::Red.on_default()),
        }
    }
}

/// The severity of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    /// `error:`, bold red.
    Error,
    /// `warning:`, bold yellow.
    Warning,
    /// `note:`, bold cyan.
    Note,
    /// `help:`, bold cyan.
    Help,
}

impl Level {
    /// Returns the label and its style.
    fn label(self) -> (&'static str, Style) {
        match self {
            Level::Error => ("error", AnsiColor::Red.on_default().bold()),
            Level::Warning => ("warning", AnsiColor::Yellow.on_default().bold()),
            Level::Note => ("note", AnsiColor::Cyan.on_default().bold()),
            Level::Help => ("help", AnsiColor::Cyan.on_default().bold()),
        }
    }
}

/// One line of command output. `anstream` writes the styles, and strips them if the stream is
/// not a terminal or `NO_COLOR` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// Progress: a verb right-aligned in bold green, then its subject:
    /// `   Switching laptop`.
    Status(&'static str, String),
    /// A diagnostic: `error: failed to switch laptop: ...`.
    Diagnostic(Level, String),
    /// A plan line: `+ host cloud: aarch64-linux`.
    Change(Mark, String),
}

impl Line {
    /// Returns a status line.
    pub(crate) fn status(verb: &'static str, text: impl Into<String>) -> Line {
        Line::Status(verb, text.into())
    }

    /// Returns an `error:` line.
    pub(crate) fn error(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Error, text.into())
    }

    /// Returns a `warning:` line.
    pub(crate) fn warning(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Warning, text.into())
    }

    /// Returns a `note:` line.
    pub(crate) fn note(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Note, text.into())
    }

    /// Returns a `help:` line.
    pub(crate) fn help(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Help, text.into())
    }

    /// Returns a plan line.
    pub(crate) fn change(mark: Mark, text: impl Into<String>) -> Line {
        Line::Change(mark, text.into())
    }

    /// Returns what the line says after its verb, its level or its mark.
    pub(crate) fn text(&self) -> &str {
        match self {
            Line::Status(_, text) | Line::Diagnostic(_, text) | Line::Change(_, text) => text,
        }
    }
}

/// Returns `text` dimmed, as what a person reads second.
pub(crate) fn dimmed(text: impl fmt::Display) -> String {
    let style = Style::new().dimmed();
    format!("{style}{text}{style:#}")
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Line::Status(verb, text) => {
                let style = AnsiColor::Green.on_default().bold();
                write!(f, "{style}{verb:>VERB$}{style:#} {text}")
            }
            Line::Diagnostic(level, text) => {
                let (label, style) = level.label();
                write!(f, "{style}{label}:{style:#} {text}")
            }
            Line::Change(mark, text) => {
                let (glyph, style) = mark.glyph();
                write!(f, "{style}{glyph}{style:#} {text}")
            }
        }
    }
}

/// Returns `duration` as cargo prints an elapsed time: `4.12s` under a minute, otherwise `4m 12s`.
#[must_use]
pub(crate) fn elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{:.2}s", duration.as_secs_f64())
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Line, Mark, elapsed};

    #[test]
    fn a_status_verb_is_right_aligned_to_twelve_columns() {
        let lines = [
            Line::status("Switching", "laptop"),
            Line::error("failed to switch laptop"),
            Line::change(Mark::New, "host cloud"),
        ];
        let shown = lines.map(|line| anstream::adapter::strip_str(&line.to_string()).to_string());
        let expected = [
            "   Switching laptop",
            "error: failed to switch laptop",
            "+ host cloud",
        ];
        assert_eq!(shown, expected.map(str::to_owned));
    }

    #[test]
    fn elapsed_time_is_seconds_under_a_minute_and_minutes_after() {
        let shown = [Duration::from_millis(4120), Duration::from_secs(252)].map(elapsed);
        assert_eq!(shown, ["4.12s".to_owned(), "4m 12s".to_owned()]);
    }
}
