//! [`Error`]: why `blob` refuses or fails a request.

use locket::{Hash, Topic};

/// Why `blob` refuses or fails a request.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The component's grant states no such container.
    #[error("container `{0}` is not granted")]
    NotGranted(String),
    /// The component's grant states the container to read only.
    #[error("container `{0}` is granted to read only")]
    ReadOnly(String),
    /// The container binds no such object.
    #[error("no object `{name}` in `{container}`")]
    NoObject {
        /// The container.
        container: Topic,
        /// The object's name.
        name: String,
    },
    /// A written value ended before it was whole.
    #[error("the content is incomplete: {0}")]
    Incomplete(String),
    /// A written value was added, and is not held whole.
    #[error("the content is not held whole")]
    Partial,
    /// The blob is not held, and no provider served it.
    #[error("blob {hash} is not held: {reasons}")]
    Unheld {
        /// The blob.
        hash: Hash,
        /// Why each provider did not serve it.
        reasons: String,
    },
    /// A pull would fill the disk.
    #[error("the disk lacks room: {needed} bytes needed, {available} available")]
    Room {
        /// The bytes the pull writes.
        needed: u64,
        /// The bytes free.
        available: u64,
    },
    /// A provider did not serve the blob whole.
    #[error("the pull failed")]
    Pull(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The store failed.
    #[error("the store failed")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The log failed, or refused.
    #[error("the log failed")]
    Log(#[from] log::Error),
    /// The kernel did not reach another host's store.
    #[error("the kernel did not reach the host")]
    Kernel(#[from] locket::Error),
    /// An event of a container holds no object.
    #[error("an object's event does not decode")]
    Decode(#[source] locket::Error),
    /// The kernel holds no declaration yet.
    #[error("no declaration")]
    Undeclared,
}

impl Error {
    /// Returns whether the request may succeed if sent again.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Unheld { .. }
            | Error::Room { .. }
            | Error::Pull(_)
            | Error::Store(_)
            | Error::Undeclared => true,
            Error::Log(error) => error.is_transient(),
            Error::Kernel(error) => matches!(error, locket::Error::Retry(_)),
            Error::NotGranted(_)
            | Error::ReadOnly(_)
            | Error::NoObject { .. }
            | Error::Incomplete(_)
            | Error::Partial
            | Error::Decode(_) => false,
        }
    }

    /// Returns the error and its causes, each after a colon: the text `locket:blobstore`'s
    /// `error` carries.
    pub(crate) fn chain(&self) -> String {
        let mut text = self.to_string();
        let mut source = std::error::Error::source(self);
        while let Some(cause) = source {
            text.push_str(": ");
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        text
    }
}

impl From<Error> for locket::Error {
    fn from(error: Error) -> locket::Error {
        if error.is_transient() {
            locket::Error::Retry(error.chain())
        } else {
            locket::Error::Reject(error.chain())
        }
    }
}
