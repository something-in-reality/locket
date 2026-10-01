//! The crate's error: the declaration naming no such host, a tree failing to export, nix failing to
//! evaluate or to answer, and a built disk departing from the layout image.nix writes.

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
    /// The declaration or the repository refused.
    #[error(transparent)]
    Lock(Box<lock::Error>),
    /// nix refused.
    #[error(transparent)]
    Nix(#[from] nix::Error),
    /// A built image's `repart-output.json` fails to parse, or describes no ESP.
    #[error(
        "expected `{}` to describe the disk's ESP, as systemd-repart's JSON output does",
        .path.display()
    )]
    Esp {
        /// The description.
        path: PathBuf,
        /// Where it departs from systemd-repart's JSON output, when it does.
        source: Option<serde_json::Error>,
    },
    /// A disk's ESP failed to read or write as FAT.
    #[error("writing the credential into the ESP of `{}`", .path.display())]
    Fat {
        /// The disk.
        path: PathBuf,
        /// What the FAT filesystem refused.
        source: std::io::Error,
    },
}

impl From<lock::Error> for Error {
    fn from(error: lock::Error) -> Self {
        Error::Lock(Box::new(error))
    }
}
