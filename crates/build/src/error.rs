//! The crate's error: the fragments stating inputs the cluster's flake cannot hold, nix failing to
//! evaluate, lock or answer, a `flake.lock` other than nix writes, a built image departing from the layout image.nix writes, and a disk
//! failing to write.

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
    #[error("expected an input's name: a letter, then letters, digits, `_` and `-`, found `{0}`")]
    InputName(String),
    /// The fragments state one input name with two references.
    #[error("{0}")]
    Inputs(String),
    /// A module's fragment states an input the cluster's flake cannot hold.
    #[error("infra's `{module}`")]
    Module {
        /// The module.
        module: String,
        /// What its fragment states.
        source: Box<Error>,
    },
    /// The list of modules fails to render as TOML.
    #[error("expected the modules to render as TOML")]
    Modules(#[source] toml::ser::Error),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// The cluster's `flake.lock` fails to parse as the lock file nix writes.
    #[error("reading {} as nix's lock file", .path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// Where it departs from nix's lock file.
        source: serde_json::Error,
    },
    /// A built image's `repart-output.json` fails to parse as systemd-repart's description of the
    /// disk.
    #[error("reading {} as systemd-repart's description of the disk", .path.display())]
    Partitions {
        /// The description.
        path: PathBuf,
        /// Where it departs from systemd-repart's JSON output.
        source: serde_json::Error,
    },
    /// A built image's partitions hold no ESP.
    #[error("expected an `esp` partition in {}, found {found:?}", .path.display())]
    Esp {
        /// The description.
        path: PathBuf,
        /// The partition types it lists.
        found: Vec<String>,
    },
    /// A disk's ESP failed to read or write as FAT.
    #[error("writing the credential into the ESP of {}", .path.display())]
    Fat {
        /// The disk.
        path: PathBuf,
        /// What the FAT filesystem refused.
        source: std::io::Error,
    },
    /// A written file failed to take its place at its destination, which a file may already hold.
    #[error("persisting {}", .path.display())]
    Persist {
        /// The destination.
        path: PathBuf,
        /// What the operating system refused.
        source: std::io::Error,
    },
}
