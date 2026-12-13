//! [`Error`], the reason `object` rejects or fails a request.

use std::io;

use schema::declaration::Mode;
use schema::object::Hash;
use schema::{Name, TopicName, Transient};

/// The reason `object` rejects or fails a request.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The component's grant does not allow it to use the container with `mode`.
    #[error("permission denied: cannot {mode} `{container}`")]
    PermissionDenied {
        /// The container, as named by the component.
        container: String,
        /// The requested use of the container.
        mode: Mode,
    },
    /// The container has no object with the name.
    #[error("no object `{name}` in `{container}`")]
    NotFound {
        /// The container.
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// An object being moved changed after it was read. No object was moved.
    #[error("object `{name}` in `{container}` changed during the move")]
    Precondition {
        /// The container.
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// A written value ended before it was complete.
    #[error("content ended early")]
    Incomplete(#[source] io::Error),
    /// The content that was read does not match its hash.
    #[error("content {0} does not match its hash")]
    Corrupt(Hash),
    /// No host with the role `object` has the content. Contains the reason from each host.
    #[error("content {hash} unavailable{}", Tried(tried))]
    Unavailable {
        /// The content's hash.
        hash: Hash,
        /// Each host that was tried, and why it did not serve the content.
        tried: Vec<(Name, schema::Error)>,
    },
    /// A request to `object` on another host failed or was rejected.
    #[error("object store on `{host}` failed")]
    Remote {
        /// The host.
        host: Name,
        /// The reason.
        #[source]
        source: schema::Error,
    },
    /// The store failed.
    #[error("object store error")]
    Store(#[source] object_store::Error),
    /// The log failed or rejected the request.
    #[error("log error")]
    Log(#[source] log::Error),
    /// An event in a container does not contain an object.
    #[error("failed to decode object event")]
    Decode(#[source] postcard::Error),
    /// The kernel has no declaration, or its declaration lists no host with the role `object`.
    #[error("no declaration")]
    Undeclared,
}

/// Formats each host that was tried with its error, as `: host: error; host: error`.
struct Tried<'a>(&'a [(Name, schema::Error)]);

impl std::fmt::Display for Tried<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut separator = ": ";
        for (host, error) in self.0 {
            write!(f, "{separator}{host}: {error}")?;
            separator = "; ";
        }
        Ok(())
    }
}

impl Transient for Error {
    /// Returns whether the request may succeed if sent again.
    fn is_transient(&self) -> bool {
        match self {
            Error::Unavailable { .. } | Error::Store(_) | Error::Undeclared => true,
            Error::Remote { source, .. } => source.is_transient(),
            Error::Log(error) => error.is_transient(),
            Error::PermissionDenied { .. }
            | Error::NotFound { .. }
            | Error::Precondition { .. }
            | Error::Incomplete(_)
            | Error::Corrupt(_)
            | Error::Decode(_) => false,
        }
    }
}
