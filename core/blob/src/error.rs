//! The crate's [`Error`].

use std::path::PathBuf;

use iroh::EndpointId;
use iroh_blobs::HashAndFormat;

/// The result of a `blob` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `blob` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The blob store failed.
    #[error(transparent)]
    Store(#[from] iroh_blobs::api::Error),
    /// A peer was unreachable.
    #[error("failed to connect to `{provider}`")]
    Connect {
        /// The peer.
        provider: EndpointId,
        /// What the connection refused.
        source: net::Error,
    },
    /// No provider served any of the content, as when none is reachable yet.
    #[error("no provider served `{}`", content.hash)]
    Unserved {
        /// The content.
        content: HashAndFormat,
    },
    /// No provider served the content whole.
    #[error("failed to fetch `{}`", content.hash)]
    Fetch {
        /// The content.
        content: HashAndFormat,
        /// What iroh-blobs' downloader refused.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A peer's store refused or failed to keep content under a prefix ([`Store::tag_at`]).
    ///
    /// [`Store::tag_at`]: crate::Store::tag_at
    #[error("failed to tag under `{prefix}` at `{store}`")]
    Tag {
        /// The peer's store.
        store: EndpointId,
        /// The prefix.
        prefix: log::Prefix,
        /// Its answer, or what the exchange failed at.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Content has no provider other than the caller.
    #[error("no provider for `{}` besides this endpoint", content.hash)]
    NoProvider {
        /// The content.
        content: HashAndFormat,
    },
    /// The disk lacks room for the content.
    #[error(
        "not enough space for `{}`: {needed} bytes needed, {available} free; free space on the \
         blob store's disk",
        content.hash
    )]
    Full {
        /// The content.
        content: HashAndFormat,
        /// The bytes the fetch writes.
        needed: u64,
        /// The bytes free on the disk.
        available: u64,
    },
    /// A consumer's record of what it keeps is not one.
    #[error("failed to read a kept record")]
    Record(#[source] identity::Error),
    /// The free space of the blob store's disk cannot be read.
    #[error("failed to read the free space of `{}`", path.display())]
    Disk {
        /// The blob store's directory.
        path: PathBuf,
        /// What the operating system refused.
        source: std::io::Error,
    },
}

impl Error {
    /// Returns whether the operation may succeed if retried as it is.
    ///
    /// A provider not reached, or not serving the content yet, is transient: the content may be
    /// served later. A failure of this host's own store or disk, a disk without room, a bad
    /// record and a refused tag stand until someone changes them.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. }
            | Error::Unserved { .. }
            | Error::Fetch { .. }
            | Error::NoProvider { .. } => true,
            Error::Store(_)
            | Error::Full { .. }
            | Error::Disk { .. }
            | Error::Record(_)
            | Error::Tag { .. } => false,
        }
    }
}

impl From<iroh_blobs::api::RequestError> for Error {
    fn from(error: iroh_blobs::api::RequestError) -> Self {
        Error::Store(error.into())
    }
}

impl From<iroh_blobs::api::ExportBaoError> for Error {
    fn from(error: iroh_blobs::api::ExportBaoError) -> Self {
        Error::Store(error.into())
    }
}

impl From<irpc::Error> for Error {
    fn from(error: irpc::Error) -> Self {
        Error::Store(error.into())
    }
}
