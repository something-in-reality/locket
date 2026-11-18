//! The crate's error: the declaration refusing, nix failing to evaluate or to answer, a built image
//! departing from the layout image.nix writes, a disk failing to write, and a host's configuration
//! breaking its grammar.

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
    /// The declaration refused.
    #[error(transparent)]
    Lock(Box<lock::Error>),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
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
    /// A host's configuration breaks the grammar build renders.
    #[error("reading a host's configuration")]
    Configuration(#[source] toml::de::Error),
}

impl From<lock::Error> for Error {
    fn from(error: lock::Error) -> Self {
        Error::Lock(Box::new(error))
    }
}
