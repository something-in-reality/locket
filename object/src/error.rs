//! [`Error`]: why `object` refuses or fails a request.

use schema::{Hash, TopicName};

/// Why `object` refuses or fails a request.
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
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// An object moved changed since it was read; nothing moved.
    #[error("object `{name}` of `{container}` changed while it was moved")]
    Changed {
        /// The container.
        container: TopicName,
        /// The object's name.
        name: String,
    },
    /// A written value ended before it was whole.
    #[error("the content is incomplete: {0}")]
    Incomplete(String),
    /// Content read is not the content its hash names.
    #[error("content {0} does not match its hash")]
    Corrupt(Hash),
    /// No host of the role `object` holds the content, or none answered.
    #[error("content {hash} is not held: {reasons}")]
    Unheld {
        /// The content's hash.
        hash: Hash,
        /// Why each host did not serve it.
        reasons: String,
    },
    /// No host of the role `object` took the content.
    #[error("no host of the role `object` took the content: {0}")]
    Untaken(String),
    /// The store failed.
    #[error("the store failed")]
    Store(#[source] object_store::Error),
    /// The log failed, or refused.
    #[error("the log failed")]
    Log(#[source] log::Error),
    /// An event of a container holds no object.
    #[error("an object's event does not decode")]
    Decode(#[source] schema::Error),
    /// A request to another host's `object` failed, or was refused.
    #[error("`object` of `{host}` failed")]
    Remote {
        /// The host.
        host: String,
        /// Why.
        #[source]
        source: schema::Error,
    },
    /// The kernel holds no declaration yet.
    #[error("no declaration")]
    Undeclared,
}

impl Error {
    /// Returns whether the request may succeed if sent again.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Unheld { .. } | Error::Untaken(_) | Error::Store(_) | Error::Undeclared => true,
            Error::Remote { source, .. } => matches!(source, schema::Error::Retry(_)),
            Error::Log(error) => error.is_transient(),
            Error::NotGranted(_)
            | Error::ReadOnly(_)
            | Error::NoObject { .. }
            | Error::Changed { .. }
            | Error::Incomplete(_)
            | Error::Corrupt(_)
            | Error::Decode(_) => false,
        }
    }
}

impl From<Error> for schema::Error {
    fn from(error: Error) -> schema::Error {
        let text = schema::Report::new(&error).to_string();
        if error.is_transient() {
            schema::Error::Retry(text)
        } else {
            schema::Error::Reject(text)
        }
    }
}
