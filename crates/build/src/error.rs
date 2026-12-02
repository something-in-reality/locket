//! The crate's error: the modules stating inputs the locket's flake cannot hold, nix failing to
//! evaluate, lock or answer, a host stating no `state-version`, a lock other than nix writes, a
//! built image departing from the layout image.nix writes, and a disk failing to write.

use std::path::PathBuf;

/// The result of a `build` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `build` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file or directory failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The text breaks the grammar of an input's name.
    #[error("invalid input name `{0}`: must be a letter, then letters, digits, `_` and `-`")]
    InputName(String),
    /// The modules state one input name with two references.
    #[error("{0}")]
    Inputs(String),
    /// A module states an input the locket's flake cannot hold.
    #[error("module `{module}`")]
    Module {
        /// The module.
        module: String,
        /// What it states.
        source: Box<Error>,
    },
    /// The list of modules fails to render as TOML.
    #[error("failed to render the modules as TOML")]
    Modules(#[source] toml::ser::Error),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// Hosts of the declaration state no `state-version`.
    #[error("{}", missing(.file, .hosts))]
    StateVersion {
        /// The locket's file.
        file: PathBuf,
        /// Each host without one, with the newest its class's module system states.
        hosts: Vec<(identity::Name, declaration::StateVersion)>,
    },
    /// A system's `configuration.json` fails to parse as this locket's form of it.
    #[error("failed to parse `{}` as a system's configuration", .path.display())]
    Configuration {
        /// The configuration.
        path: PathBuf,
        /// Where it departs from the form.
        source: serde_json::Error,
    },
    /// The locket's `flake.lock` fails to parse as the lock file nix writes.
    #[error("failed to parse `{}` as nix's lock file", .path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// Where it departs from nix's lock file.
        source: serde_json::Error,
    },
    /// A built image's `repart-output.json` fails to parse as systemd-repart's description of the
    /// disk.
    #[error("failed to parse `{}` as systemd-repart output", .path.display())]
    Partitions {
        /// The description.
        path: PathBuf,
        /// Where it departs from systemd-repart's JSON output.
        source: serde_json::Error,
    },
    /// A built image's partitions hold no ESP.
    #[error("missing `esp` partition in `{}`: found {found:?}", .path.display())]
    Esp {
        /// The description.
        path: PathBuf,
        /// The partition types it lists.
        found: Vec<String>,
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

/// Returns the refusal for `hosts`, each without a `state-version` in the locket's file `file`:
/// what to add for each.
fn missing(
    file: &std::path::Path,
    hosts: &[(identity::Name, declaration::StateVersion)],
) -> String {
    let mut text = format!(
        "missing `state-version` in `{}`: a host's is the release it was first installed with, \
         and a host new to the locket takes the newest; add",
        file.display()
    );
    for (host, version) in hosts {
        text.push_str(&format!("\n  [hosts.{host}] state-version = {version}"));
    }
    text
}
