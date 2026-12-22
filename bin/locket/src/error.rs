//! [`Refusal`], an error that stops any command, and [`report`], what the command prints for its
//! error.

use std::fmt::Write as _;

use schema::Name;
use schema::declaration::Unexported;

use crate::line::Line;

/// An error that stops the command.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files do not produce a valid declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// Nix fails to evaluate the files, or an app's flake.
    #[error("failed to evaluate the locket with nix")]
    Nix(#[source] crate::nix::Error),
    /// The database does not respond, and no other source shows what is running, or a declaration
    /// is being published.
    #[error("the database is unreachable")]
    Unreachable(#[source] database::Error),
    /// Neither any host nor the operator's kernel has a declaration.
    #[error("no declaration has been published")]
    Undeclared,
    /// `diff --offline` has no observation of the locket on this machine that this version reads.
    #[error("the locket was not observed on this machine")]
    Unobserved,
    /// The deploy would change something, and standard input is not a terminal to ask at.
    #[error("cannot ask for confirmation: standard input is not a terminal")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a newer declaration")]
    Superseded,
    /// This machine is not a host of any locket, and `-C` was not given.
    #[error("this machine is not a host of any locket")]
    Unfound,
    /// The command names a locket other than the one this machine is a host of.
    #[error("this machine is a host of `{member}`, not `{named}`")]
    Foreign {
        /// The locket the command names.
        named: Name,
        /// The locket this machine is a host of.
        member: Name,
    },
    /// Another deploy of the locket is running on this machine.
    #[error("another deploy of `{0}` is running on this machine")]
    Locked(Name),
    /// The host has not exactly one component that exports the interface of the command's
    /// request, so the command sends it to none.
    #[error(transparent)]
    Unexported(Box<Unexported>),
}

impl From<Unexported> for Refusal {
    fn from(unexported: Unexported) -> Refusal {
        Refusal::Unexported(Box::new(unexported))
    }
}

impl Refusal {
    /// Returns a suggestion for fixing the error, printed after it as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Refusal::Unasked => Some("pass `--yes` to apply the changes without asking".to_owned()),
            Refusal::Unfound => Some("pass `-C <DIR>` with the locket's directory".to_owned()),
            Refusal::Unobserved => Some("run `locket diff` without `--offline`".to_owned()),
            Refusal::Superseded => Some("run `locket deploy` again".to_owned()),
            Refusal::Manifest(error) => error.help(),
            _ => None,
        }
    }
}

/// Returns what the command prints for `error`: an `error:` line with the chain of causes, then a
/// `help:` line if the error has a suggestion.
#[must_use]
pub fn report(error: &anyhow::Error) -> String {
    let mut lines = format!("{}\n", Line::error(format!("{error:#}")));
    if let Some(help) = error.downcast_ref::<Refusal>().and_then(Refusal::help) {
        writeln!(lines, "{}", Line::help(help)).expect("a string accepts every write");
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{Refusal, report};

    #[test]
    fn an_error_is_reported_with_its_causes_on_one_line_then_its_help() {
        let error = anyhow::Error::from(Refusal::Unasked).context("failed to deploy");
        let reported = report(&error);
        let expected = "error: failed to deploy: cannot ask for confirmation: standard input is \
            not a terminal\nhelp: pass `--yes` to apply the changes without asking\n";
        assert_eq!(
            anstream::adapter::strip_str(&reported).to_string(),
            expected
        );
    }
}
