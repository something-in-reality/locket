//! [`Error`]: why `object` refuses or fails a request.

use std::io;

use schema::declaration::Mode;
use schema::object::Hash;
use schema::{Name, TopicName};

/// Why `object` refuses or fails a request.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The component's grant does not let it use the container as `mode`.
    #[error("`{container}` is not granted to {mode}")]
    PermissionDenied {
        /// The container, as the component named it.
        container: String,
        /// How the container was to be used.
        mode: Mode,
    },
    /// The container binds no such object.
    #[error("no object `{name}` in `{container}`")]
    NotFound {
        /// The container.
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// An object moved changed since it was read; nothing moved.
    #[error("object `{name}` of `{container}` changed while it was moved")]
    Precondition {
        /// The container.
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// A written value ended before it was whole.
    #[error("the content ended before it was whole")]
    Incomplete(#[source] io::Error),
    /// Content read is not the content its hash names.
    #[error("content {0} does not match its hash")]
    Corrupt(Hash),
    /// No host of the role `object` holds the content; why each did not.
    #[error("content {hash} unavailable{}", Tried(tried))]
    Unavailable {
        /// The content's hash.
        hash: Hash,
        /// Each host tried and why it did not serve the content.
        tried: Vec<(Name, schema::Error)>,
    },
    /// A request to another host's `object` failed, or was refused.
    #[error("`object` of `{host}` failed")]
    Remote {
        /// The host.
        host: Name,
        /// Why.
        #[source]
        source: schema::Error,
    },
    /// The store failed.
    #[error("the store failed")]
    Store(#[source] object_store::Error),
    /// The log failed, or refused.
    #[error("the log failed")]
    Log(#[source] log::Error),
    /// An event of a container holds no object.
    #[error("an object's event does not decode")]
    Decode(#[source] postcard::Error),
    /// The kernel holds no declaration, or none that states a host of the role `object`.
    #[error("no declaration")]
    Undeclared,
}

/// Writes each host tried and its error: `: host: error; host: error`.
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

impl Error {
    /// Returns whether the request may succeed if sent again.
    #[must_use]
    pub fn is_transient(&self) -> bool {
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

impl From<Error> for schema::Error {
    fn from(error: Error) -> schema::Error {
        schema::Error::of(&error, error.is_transient())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A remote error is as transient as the error it carries.
    #[test]
    fn a_remote_error_is_as_transient_as_its_source() {
        let host: Name = "alpha".parse().expect("a name");
        let remote = |source| Error::Remote {
            host: host.clone(),
            source,
        };
        assert!(remote(schema::Error::Retry("down".into())).is_transient());
        assert!(!remote(schema::Error::Reject("no".into())).is_transient());
    }

    // Content no host serves is retried; content that does not match its hash is not.
    #[test]
    fn unavailable_content_is_transient_and_corrupt_content_is_not() {
        let error = Error::Unavailable {
            hash: Hash([0; 32]),
            tried: Vec::new(),
        };
        assert!(error.is_transient());
        assert!(!Error::Corrupt(Hash([0; 32])).is_transient());
    }
}
