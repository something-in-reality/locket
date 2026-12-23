//! [`Error`], the error returned when running a program, or reading nix's output, fails.

use std::path::PathBuf;

use locket::schema;
use locket::schema::nix::{Exited, StorePath};
use wasip3::filesystem::types::ErrorCode;

/// An error from running a program or reading nix's output.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request to locket failed: a program did not start, a file could not be read or written,
    /// or the database or another host's store did not respond or rejected the request.
    #[error(transparent)]
    Locket(locket::Error),
    /// A program exited with a status other than 0.
    #[error(transparent)]
    Exited(#[from] Exited),
    /// A value printed by nix, or a setting that names one, does not parse.
    #[error("invalid {what}: `{value}`")]
    Invalid {
        /// A description of the value.
        what: &'static str,
        /// The value.
        value: String,
    },
    /// Copying from the builder failed. A copy does not change anything the host runs, so it is
    /// attempted again.
    #[error("failed to fetch")]
    Fetch(#[source] Box<Error>),
    /// The builder refused to build a path that the host needs, and published why.
    #[error("the build of `{0}` failed")]
    Unbuilt(StorePath),
    /// A derivation has no output at the path that the declaration names beside it.
    #[error("the derivation does not build `{0}`")]
    Unnamed(StorePath),
    /// A derivation to build is not in the builder's store yet: the command copies it to the
    /// builder after it sends the builder the declaration, so the build is attempted again.
    #[error("derivation `{0}` is not in the store yet")]
    Uncopied(StorePath),
    /// The activation of a system failed: its last lines, or the service manager's result.
    #[error("activation failed: {0}")]
    Activation(String),
    /// The host runs this system instead of the one it was to switch to.
    #[error("host is running `{0}` instead")]
    Runs(StorePath),
    /// The host gave up a system that it tried, for this reason.
    #[error("{0}")]
    GivenUp(String),
}

impl schema::Transient for Error {
    /// Returns whether the operation may succeed if retried: a transient request to locket, a
    /// fetch ([`Error::Fetch`]), or a build whose derivation is not copied yet
    /// ([`Error::Uncopied`]).
    fn is_transient(&self) -> bool {
        match self {
            Error::Locket(error) => error.is_transient(),
            Error::Fetch(_) | Error::Uncopied(_) => true,
            Error::Exited(_)
            | Error::Invalid { .. }
            | Error::Unbuilt(_)
            | Error::Unnamed(_)
            | Error::Activation(_)
            | Error::Runs(_)
            | Error::GivenUp(_) => false,
        }
    }
}

impl From<schema::ParseError> for Error {
    /// Converts text nix printed that does not parse into [`Error::Invalid`].
    fn from(error: schema::ParseError) -> Error {
        Error::Invalid {
            what: error.expected(),
            value: error.found().to_owned(),
        }
    }
}

impl From<locket::Error> for Error {
    /// Converts a failure of locket, where a program exited unsuccessfully into
    /// [`Error::Exited`].
    fn from(error: locket::Error) -> Error {
        match error {
            locket::Error::Exited(exited) => Error::Exited(exited),
            error => Error::Locket(error),
        }
    }
}

impl From<schema::Error> for Error {
    /// Converts a failed request into [`Error::Locket`].
    fn from(error: schema::Error) -> Error {
        Error::Locket(error.into())
    }
}

impl From<postcard::Error> for Error {
    /// Converts a decoding failure into a rejected request to locket.
    fn from(error: postcard::Error) -> Error {
        schema::Error::from(error).into()
    }
}

/// Returns the error of `operation` on `path`, a `wasi:filesystem` operation that failed with
/// `code`.
pub(crate) fn failed(operation: &'static str, path: impl Into<PathBuf>, code: ErrorCode) -> Error {
    Error::Locket(locket::Error::Filesystem {
        operation,
        path: path.into(),
        code,
    })
}

/// The result of running a program or reading nix's output.
pub type Result<T, E = Error> = std::result::Result<T, E>;
