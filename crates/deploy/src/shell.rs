//! What the commands print on standard error besides their output: a failure after `error:`
//! with its causes and its [`Help`], advice after `help:`, as rustc prints them; and [`Closed`],
//! standard output's reader leaving.

use std::io;

use anstyle::{AnsiColor, Style};

/// The style of the label `error:`, clap's for its errors.
pub const ERROR: Style = AnsiColor::Red.on_default().bold();

/// A failure with what its reader can do, which follows it as its own `help:` line, as rustc
/// prints one.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Help {
    message: String,
    help: String,
}

impl Help {
    /// Returns the failure `message` with `help`.
    pub fn new(message: impl Into<String>, help: impl Into<String>) -> Help {
        Help {
            message: message.into(),
            help: help.into(),
        }
    }
}

/// Returns the help of the first error in `error`'s chain that carries one.
fn help(error: &anyhow::Error) -> Option<&str> {
    error.chain().find_map(|cause| {
        let declared = cause.downcast_ref::<declaration::Error>();
        let refused = cause.downcast_ref::<crate::Refusal>();
        (cause.downcast_ref::<Help>().map(|help| help.help.as_str()))
            .or_else(|| declared.and_then(declaration::Error::help))
            .or_else(|| refused.and_then(crate::Refusal::help))
    })
}

/// Prints `error` on standard error after `error:` and `subject`: its message, then its causes,
/// then its help as a line of its own.
pub fn failed(subject: &str, error: &anyhow::Error) {
    anstream::eprintln!("{ERROR}error:{ERROR:#} {subject}{error:?}");
    if let Some(help) = help(error) {
        advise(help);
    }
}

/// Returns `error` as [`failed`] prints it, without styles: its chain, then its help on a line
/// of its own.
#[must_use]
pub fn rendered(error: &anyhow::Error) -> String {
    match help(error) {
        Some(help) => format!("{error:?}\nhelp: {help}"),
        None => format!("{error:?}"),
    }
}

/// Prints `help` to standard error as rustc prints advice: a line of its own after `help:`.
pub fn advise(help: &str) {
    let style = Style::new().bold();
    anstream::eprintln!("{style}help:{style:#} {help}");
}

/// Standard output's reader left, as `locket log | head` does: the commands that print records
/// stop, and the process exits 0.
#[derive(Debug, thiserror::Error)]
#[error("standard output closed")]
pub struct Closed;

/// Returns `error`, a failed write to standard output, as [`Closed`] when its reader left, and
/// as itself otherwise.
#[must_use]
pub fn output(error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        Closed.into()
    } else {
        anyhow::Error::from(error).context("failed to write to standard output")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closed_output_is_closed() {
        let closed = output(io::ErrorKind::BrokenPipe.into()).context("failed to print");
        assert!(closed.is::<Closed>());
        assert!(!output(io::ErrorKind::StorageFull.into()).is::<Closed>());
        let elsewhere = anyhow::Error::from(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(!elsewhere.is::<Closed>());
    }
}
