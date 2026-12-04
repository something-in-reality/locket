//! The crate's [`Error`].

use std::path::PathBuf;

/// The result of a `build` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `build` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A file or directory failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The text breaks the grammar of an input's name.
    #[error("invalid input name `{0}`: must be a letter, then letters, digits, `_` and `-`")]
    InputName(String),
    /// The parts state one input name with two references.
    #[error("mismatched references for input `{input}`: `{held}` {stated}, `{other}` in `{part}`")]
    Inputs {
        /// The input.
        input: String,
        /// The reference stated first.
        held: String,
        /// Where it is stated.
        stated: String,
        /// The other reference.
        other: String,
        /// The part that states it.
        part: String,
    },
    /// A part states an input the locket's flake cannot hold.
    #[error("part `{part}`")]
    Part {
        /// The part.
        part: String,
        /// What it states.
        source: Box<Error>,
    },
    /// The locket refused: the key is not its own.
    #[error(transparent)]
    Declaration(#[from] declaration::Error),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// The locket's file states no `state-version` of a class it has hosts of.
    #[error("missing `state-version` in `{}`", .file.display())]
    StateVersion {
        /// The locket's file.
        file: PathBuf,
        /// Each class without one, with the newest its module system states, which a locket
        /// new to the class takes.
        classes: Vec<(declaration::Class, declaration::StateVersion)>,
    },
    /// A system's `configuration.json` states a value out of its grammar.
    #[error("invalid {expected} `{found}`")]
    Value {
        /// What the grammar spells.
        expected: &'static str,
        /// The text found.
        found: String,
    },
    /// The locket's `flake.lock` fails to parse as the lock file nix writes.
    #[error("failed to parse `{}` as nix's lock file", .path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// Where it departs from nix's lock file.
        source: serde_json::Error,
    },
    /// A built image's `repart-output.json` fails to parse as systemd-repart's description.
    #[error("failed to parse `{}` as systemd-repart output", .path.display())]
    Partitions {
        /// The description.
        path: PathBuf,
        /// Where it departs from systemd-repart's JSON output.
        source: serde_json::Error,
    },
    /// A built image's partitions hold no ESP.
    #[error("missing `esp` partition in `{}`", .path.display())]
    Esp {
        /// The description.
        path: PathBuf,
        /// The type of each partition it describes.
        found: Vec<String>,
    },
    /// A system's `configuration.json` fails to parse as [`System`](crate::System).
    #[error("failed to parse `{}` as a system's configuration", .path.display())]
    Configuration {
        /// The file.
        path: PathBuf,
        /// Where it departs from the configuration.
        source: serde_json::Error,
    },
    /// A disk's ESP, or a volume carrying a credential, failed to read or write as FAT.
    #[error("failed to write the credential into the FAT volume of `{}`", .path.display())]
    Fat {
        /// The disk.
        path: PathBuf,
        /// What the FAT filesystem refused.
        source: std::io::Error,
    },
}

impl Error {
    /// Returns what the error's reader can do, which follows it as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Error::StateVersion { classes, .. } => {
                let mut help = String::from(
                    "a class's is the release its first hosts were installed with, and a locket \
                     new to the class takes the newest; add to `[locket] state-version`",
                );
                for (class, newest) in classes {
                    help.push_str(&format!("\n  {class} = {newest}"));
                }
                Some(help)
            }
            _ => None,
        }
    }
}
