//! The crate's [`Error`].

use std::path::PathBuf;

use iroh::EndpointId;
use iroh::endpoint::ConnectError;
use iroh_blobs::{Hash, HashAndFormat};
use url::Url;

/// The result of an `object` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `object` refuses.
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
        source: ConnectError,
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
    /// The text is not a [`Prefix`](crate::Prefix).
    #[error("invalid tag prefix `{found}`: must be one non-empty segment without `/`")]
    Prefix {
        /// The text read as a prefix.
        found: String,
    },
    /// Content has no provider other than the caller.
    #[error("no provider for `{}` besides this endpoint", content.hash)]
    NoProvider {
        /// The content.
        content: HashAndFormat,
    },
    /// The disk lacks room for the content: of a store with an archive, room for a blob above
    /// [`Archive::min_free`](crate::Archive) that dropping every archived blob would not make.
    #[error(
        "not enough space for `{}`: {needed} bytes needed, {available} free; free space on the \
         blob store's disk",
        content.hash
    )]
    Full {
        /// The content, or the blob.
        content: HashAndFormat,
        /// The bytes the fetch writes.
        needed: u64,
        /// The bytes free on the disk, above `min_free` for a store with an archive.
        available: u64,
    },
    /// A consumer's record of what it keeps is not one.
    #[error("failed to read a kept record")]
    Record(#[source] identity::Error),
    /// The archive's bucket failed, or refused a request.
    #[error("archive failed")]
    Archive(#[from] object_store::Error),
    /// An object of the archive holds other content than its key names.
    #[error("archived `{hash}` holds `{found}`")]
    Mismatch {
        /// The hash its key names.
        hash: Hash,
        /// The hash of what it holds.
        found: Hash,
    },
    /// The URL names no archive locket reaches.
    #[error("invalid archive `{url}`: expected `gs://<bucket>`")]
    Scheme {
        /// The URL.
        url: Url,
    },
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
    /// served later; so is an archive's failure other than a refusal of the request itself. A
    /// failure of this host's own store or disk, a disk without room, a bad prefix or archive,
    /// and an archived object of other content stand until someone changes them.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. }
            | Error::Unserved { .. }
            | Error::Fetch { .. }
            | Error::NoProvider { .. } => true,
            Error::Archive(source) => matches!(
                source,
                object_store::Error::Generic { .. } | object_store::Error::JoinError { .. }
            ),
            Error::Store(_)
            | Error::Prefix { .. }
            | Error::Full { .. }
            | Error::Disk { .. }
            | Error::Mismatch { .. }
            | Error::Record(_)
            | Error::Scheme { .. } => false,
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
