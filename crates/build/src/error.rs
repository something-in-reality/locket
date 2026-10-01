//! The crate's error: the declaration naming no such host, a tree failing to export, nix failing to
//! evaluate or to answer, and a disk image departing from the layout image.nix writes.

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
    /// A disk image's partition table failed to read as GPT.
    #[error("reading the partition table of `{}`", .path.display())]
    PartitionTable {
        /// The image.
        path: PathBuf,
        /// What the GPT reader refused.
        source: gpt::GptError,
    },
    /// A disk image's partition table holds no ESP.
    #[error(
        "expected an ESP in the partition table of `{}`, found none; a composed system's \
         `system.build.image` holds one",
        .path.display()
    )]
    Esp {
        /// The image.
        path: PathBuf,
    },
    /// A disk image's ESP failed to read or write as FAT.
    #[error("writing the credential into the ESP of `{}`", .path.display())]
    Fat {
        /// The image.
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
