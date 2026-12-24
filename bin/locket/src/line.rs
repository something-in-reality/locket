use std::fmt;
use std::time::Duration;

use anstyle::{AnsiColor, Style};
use jiff::Timestamp;
use jiff::tz::TimeZone;

/// The width that a status verb is right-aligned to, as in cargo.
const VERB: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    New,
    Change,
    Remove,
}

impl Mark {
    fn glyph(self) -> (char, Style) {
        match self {
            Mark::New => ('+', AnsiColor::Green.on_default()),
            Mark::Change => ('~', AnsiColor::Yellow.on_default()),
            Mark::Remove => ('-', AnsiColor::Red.on_default()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Error,
    Warning,
    Note,
    Help,
}

impl Level {
    fn label(self) -> (&'static str, Style) {
        match self {
            Level::Error => ("error", AnsiColor::Red.on_default().bold()),
            Level::Warning => ("warning", AnsiColor::Yellow.on_default().bold()),
            Level::Note => ("note", AnsiColor::Cyan.on_default().bold()),
            Level::Help => ("help", AnsiColor::Cyan.on_default().bold()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    Status(&'static str, String),
    Diagnostic(Level, String),
    Change(Mark, String),
}

impl Line {
    pub(crate) fn status(verb: &'static str, text: impl Into<String>) -> Line {
        Line::Status(verb, text.into())
    }

    pub(crate) fn error(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Error, text.into())
    }

    pub(crate) fn warning(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Warning, text.into())
    }

    pub(crate) fn note(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Note, text.into())
    }

    pub(crate) fn help(text: impl Into<String>) -> Line {
        Line::Diagnostic(Level::Help, text.into())
    }

    pub(crate) fn change(mark: Mark, text: impl Into<String>) -> Line {
        Line::Change(mark, text.into())
    }

    pub(crate) fn text(&self) -> &str {
        match self {
            Line::Status(_, text) | Line::Diagnostic(_, text) | Line::Change(_, text) => text,
        }
    }
}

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

/// Returns the time `millis` milliseconds after the Unix epoch, as this machine's clock on the wall says it.
pub(crate) fn time(millis: u64) -> String {
    let time = i64::try_from(millis).ok();
    let time = time.and_then(|millis| Timestamp::from_millisecond(millis).ok());
    let time = time
        .unwrap_or_default()
        .to_zoned_datetime(TimeZone::system());
    time.strftime("%b %d %H:%M:%S").to_string()
}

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
