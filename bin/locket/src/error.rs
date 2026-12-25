use std::fmt::Write as _;
use std::path::PathBuf;

use schema::Name;

use crate::line::Line;
use crate::loss;

#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error(transparent)]
    Manifest(manifest::Error),
    #[error("failed to evaluate the locket with nix")]
    Nix(#[source] crate::nix::Error),
    /// The files in this directory lock another release than this one.
    #[error("the files in `{}` lock another release of locket", .0.display())]
    Another(PathBuf),
    #[error("neither `locket.nix` nor `chain/<name>.nix` in this directory or above it")]
    Unfound,
    #[error("failed to read what this machine runs")]
    Locketd(#[source] schema::Error),
    #[error("this machine has no declaration, so it cannot say who may deploy")]
    Undeclared,
    #[error("failed to open `{0}` for the locket `{1}`")]
    Unopened(String, Name, #[source] schema::Error),
    #[error("{0}, which takes the locket's key, and that is not on this machine")]
    Keyless(String),
    #[error("`{}` is not a sealed file", .0.display())]
    Unsealed(PathBuf, #[source] seal::Error),
    /// The machine is of the first locket, and the files of the second.
    #[error("this machine is a host of the locket `{0}`, not of `{1}`")]
    Elsewhere(Name, Name),
    #[error("{what} would be at `{}`, in the locket's directory `{}`", .path.display(), .directory.display())]
    Inside {
        what: &'static str,
        path: PathBuf,
        directory: PathBuf,
    },
    #[error("cannot ask for confirmation: standard input is not a terminal")]
    Unasked,
    #[error("failed to give {0} what it builds")]
    Ungiven(Name),
    /// These would lose what cannot be made again.
    #[error("the deploy loses what cannot be made again: {}", listed(.0))]
    Unnamed(Vec<String>),
    /// The person named this, and the deploy loses these.
    #[error("the deploy loses nothing named `{0}`")]
    Unlost(String, Vec<String>),
    /// The person named this, and these controllers cannot say yet what the deploy loses.
    #[error("`{0}` cannot be named yet: {silent} cannot say what the deploy loses", silent = .1.join(", "))]
    Unknown(String, Vec<String>),
    #[error("deploy cancelled")]
    Cancelled,
}

impl Refusal {
    #[must_use]
    pub fn help(&self) -> Option<String> {
        let help = match self {
            Refusal::Manifest(error) => return error.help(),
            Refusal::Another(directory) => {
                return Some(format!("run `nix run {}#locket`", directory.display()));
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
            Refusal::Unsealed(path, _) => {
                return Some(format!("seal its value: `locket seal {}`", path.display()));
            }
            Refusal::Keyless(_) => {
                "run the command on the machine that has the key, or restore the key with `locket key import`"
            }
            Refusal::Unopened(path, _, schema::Error::Reject(_)) => {
                return Some(format!(
                    "a sealed file opens for the locket that it was sealed for, on the hosts that it names: \
                     run the command on one of them, or seal its value again with `locket seal {path}`"
                ));
            }
            Refusal::Unnamed(resources) => {
                let options: Vec<String> = resources.iter().map(|it| loss::option(it)).collect();
                let it = if resources.len() == 1 { "it" } else { "them" };
                return Some(format!("pass `{}` to lose {it}", options.join(" ")));
            }
            Refusal::Unlost(_, resources) if resources.is_empty() => {
                "deploy without `--losing`: nothing is lost that cannot be made again"
            }
            Refusal::Unlost(_, resources) => {
                return Some(format!("it loses {}", listed(resources)));
            }
            Refusal::Unknown(..) => {
                "run `locket diff` again: once every controller answers, it shows what is lost and how to name it"
            }
            Refusal::Elsewhere(_, locket) => {
                return Some(format!("run the command on a host of `{locket}`"));
            }
            Refusal::Ungiven(builder) => {
                return Some(format!(
                    "run `locket deploy` again once the cause is gone: the copy goes on from what {builder} has"
                ));
            }
            Refusal::Inside { .. } => {
                "choose a directory outside: nix copies the locket's to its store, which every user of the \
                 machine can read"
            }
            Refusal::Unasked => "pass `--yes` to deploy without asking",
            Refusal::Nix(_) | Refusal::Unopened(..) | Refusal::Cancelled => return None,
        };
        Some(help.to_owned())
    }
}

fn listed(resources: &[String]) -> String {
    let resources: Vec<String> = resources.iter().map(|it| format!("`{it}`")).collect();
    resources.join(", ")
}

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
