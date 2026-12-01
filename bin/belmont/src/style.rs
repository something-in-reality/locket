//! The styles of what `plan`, `apply` and `status` print: [`Word`], a state word in the colour of
//! what it says, and [`Heading`], bold. `anstream`'s macros and streams write them, and strip
//! them where the stream is no terminal or `NO_COLOR` is set. [`duration`] is the one
//! form a duration prints in.

use std::fmt::{self, Display};
use std::time::Duration;

use jiff::fmt::friendly::SpanPrinter;

use anstyle::{AnsiColor, Style};

/// A state word, as `new` or `failed`, written in its colour: new green; changes and built
/// yellow; running and unchanged blue; undeclared and removed magenta; failed red; left and
/// pending dimmed. The words of the services' changes take the colour of their plan's word.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Word<T>(pub(crate) T);

impl<T: Display> Display for Word<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = self.0.to_string();
        let style = match word.as_str() {
            "new" | "created" => AnsiColor::Green.on_default(),
            "changes" | "built" | "updated" => AnsiColor::Yellow.on_default(),
            "running" | "unchanged" => AnsiColor::Blue.on_default(),
            "undeclared" | "removed" | "deleted" | "archived" => AnsiColor::Magenta.on_default(),
            "failed" => AnsiColor::Red.on_default().bold(),
            _ => Style::new().dimmed(),
        };
        write!(f, "{style}{word}{style:#}")
    }
}

/// A heading, written bold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heading<T>(pub(crate) T);

impl<T: Display> Display for Heading<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let style = Style::new().bold();
        write!(f, "{style}{}{style:#}", self.0)
    }
}

/// Returns `duration` in jiff's friendly format, as `30s` or `10m`.
pub(crate) fn duration(duration: Duration) -> String {
    SpanPrinter::new().unsigned_duration_to_string(&duration)
}
