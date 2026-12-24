//! [`Error`]: why a controller did not read or change a project.

use std::io;

use aws_lc_rs::error::{KeyRejected, Unspecified};
use http::uri::InvalidUri;
use locket::schema::Transient;
use rustls_pki_types::pem;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("the token of `google-cloud` is not a service account key")]
    Key(#[source] serde_json::Error),
    #[error("service account private key is not PKCS #8 PEM")]
    Pem(#[source] pem::Error),
    #[error("service account private key is not an RSA key")]
    Rsa(#[source] KeyRejected),
    #[error("failed to sign with the service account key")]
    Sign(#[source] Unspecified),
    #[error(transparent)]
    Provider(#[from] provider::Error),
    #[error("invalid URL `{url}`")]
    Url {
        url: String,
        #[source]
        source: url::ParseError,
    },
    /// A stopped instance did not start, for example because its zone lacks the capacity now.
    #[error("the machine of `{host}` does not start")]
    Start {
        host: String,
        #[source]
        source: Box<Error>,
    },
    /// Compute Engine did not list what the project has in a zone, a region or at all.
    #[error("Compute Engine did not list all of `{scope}`: {why}")]
    Unlisted { scope: String, why: String },
    #[error("operation failed: {0}")]
    Operation(String),
    /// An operation had not finished after its last poll.
    #[error("operation `{0}` did not finish in time")]
    Unfinished(String),
    /// Cloud Storage began a resumable upload without a session URL, or with an invalid one.
    #[error("{host} started an upload without a valid session")]
    Session {
        host: String,
        #[source]
        source: Option<InvalidUri>,
    },
    /// Cloud Storage stored only a part of an upload's chunk.
    #[error("{host} stored only part of an upload chunk")]
    Partial { host: String },
    #[error("project `{project}` does not exist")]
    Project { project: String },
    #[error("address `{address}` has no IP address yet")]
    Unaddressed { address: String },
    #[error("failed to make the disk of `{host}`")]
    Image {
        host: String,
        #[source]
        source: provider::disk::Error,
    },
    #[error(transparent)]
    Open(#[from] locket::schema::Error),
    #[error("the declaration has no credential of `{0}`")]
    Uncredentialed(String),
    #[error("failed to archive a disk")]
    Archive(#[source] io::Error),
    /// The bucket that is to follow is somebody else's, or not made yet.
    #[error("the locket keeps the bucket until it has `{next}`")]
    Next { next: String, exists: bool },
    #[error("the bucket name `{bucket}` is another project's: name another in `storage`")]
    Taken {
        bucket: String,
        #[source]
        source: provider::Error,
    },
    #[error("the number of the project `{project}` is {number}, not {said}")]
    Number {
        project: String,
        number: String,
        said: u64,
    },
    #[error("invalid JWK for a host's key")]
    Jwk(#[source] serde_json::Error),
}

impl Transient for Error {
    /// A machine that does not start, for whatever reason, is started again: its host is off until it does.
    fn is_transient(&self) -> bool {
        match self {
            Error::Provider(error) => error.is_transient(),
            Error::Image { source, .. } => source.is_transient(),
            Error::Open(error) => error.is_transient(),
            Error::Start { .. }
            | Error::Unlisted { .. }
            | Error::Partial { .. }
            | Error::Unaddressed { .. } => true,
            Error::Next { exists, .. } => !exists,
            Error::Key(_)
            | Error::Pem(_)
            | Error::Rsa(_)
            | Error::Sign(_)
            | Error::Url { .. }
            | Error::Uncredentialed(_)
            | Error::Operation(_)
            | Error::Unfinished(_)
            | Error::Session { .. }
            | Error::Project { .. }
            | Error::Archive(_)
            | Error::Taken { .. }
            | Error::Number { .. }
            | Error::Jwk(_) => false,
        }
    }
}

pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;
