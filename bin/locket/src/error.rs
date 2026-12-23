//! [`Refusal`], an error that stops a command, and [`report`], what the command prints for its error.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::line::Line;

/// Why the command stops.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files do not make a declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// Nix fails to evaluate the files.
    #[error("failed to evaluate the locket with nix")]
    Nix(#[source] crate::nix::Error),
    /// The files in this directory lock another release of locket than this one, which evaluates
    /// and declares them. `bin/locket` becomes that one.
    #[error("the files in `{}` lock another release of locket", .0.display())]
    Another(PathBuf),
    /// The files lock another release of locket than made the running declaration, and this differs
    /// too.
    #[error("the files bring another release of locket, and {0} differ too")]
    Together(&'static str),
    /// No directory has a `locket.nix`.
    #[error("no `locket.nix` in this directory or above it")]
    Unfound,
    /// The machine's `locketd` does not say what it runs, as where there is none.
    #[error("failed to read what this machine runs")]
    Locketd(#[source] schema::Error),
    /// This machine's `locketd` has no declaration.
    #[error("this machine has no declaration, so it cannot say who may deploy")]
    Undeclared,
    /// The secret at this path in the locket's directory is not opened.
    #[error("failed to read secret `{0}`")]
    Unopened(String, #[source] schema::Error),
    /// Something needs the locket's key, which is not on this machine.
    #[error("{0}, which takes the locket's key, and that is not on this machine")]
    Keyless(String),
    /// The deploy would change something, and standard input is not a terminal to ask at.
    #[error("cannot ask for confirmation: standard input is not a terminal")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
}

impl Refusal {
    /// Returns a suggestion for fixing the error, printed after it as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        let help = match self {
            Refusal::Manifest(error) => return error.help(),
            Refusal::Another(directory) => {
                return Some(format!("run `nix run {}#locket`", directory.display()));
            }
            Refusal::Together(_) => {
                "deploy the release by itself: put back everything but `flake.lock`, and deploy the rest \
                 once every host runs it"
            }
            Refusal::Unfound => "pass `-C <DIR>` with the locket's directory",
            Refusal::Locketd(_) => {
                "run the command on a host of the locket, whose first host is made by `locket key \
                 credential <HOST> <DIR>`"
            }
            Refusal::Undeclared => {
                "make a host's first files with `locket key credential <HOST> <DIR>`, where the \
                 locket's key is"
            }
            Refusal::Keyless(_) => {
                "run the command where the key is, or restore the key with `locket key import`"
            }
            Refusal::Unopened(path, schema::Error::Reject(_)) => {
                return Some(format!(
                    "a sealed file opens only at the path it was sealed for: if it was moved, move it \
                     back and run `locket seal {path} --from <OLD>`"
                ));
            }
            Refusal::Unasked => "pass `--yes` to deploy without asking",
            Refusal::Nix(_) | Refusal::Unopened(..) | Refusal::Cancelled => return None,
        };
        Some(help.to_owned())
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
                        not a terminal\nhelp: pass `--yes` to deploy without asking\n";
        assert_eq!(
            anstream::adapter::strip_str(&reported).to_string(),
            expected
        );
    }
}
