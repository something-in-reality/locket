//! [`Error`], the error returned when running a program, or reading nix's output, fails.

use std::path::PathBuf;

use locket::schema;
use locket::schema::nix::{BuildError, Exited, StorePath, SwitchError};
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
    /// The host's store failed to add a fetched path: a substitution or a copy failed. A fetch
    /// does not change anything the host runs, so it is retried.
    #[error("failed to fetch")]
    Fetch(#[source] Box<Error>),
    /// The host's builder has no narinfo of a path the host needs: it neither holds nor builds
    /// it.
    #[error("no builder has `{0}`")]
    Uncached(StorePath),
    /// A derivation to build is not in the builder's store yet: the command copies it to the
    /// builder after it sends the builder the declaration, so the build is attempted again.
    #[error("derivation `{0}` is not in the store yet")]
    Uncopied(StorePath),
    /// A builder's narinfo of a path that is not content-addressed carries no signature by a
    /// key the declaration trusts, so nix would refuse it.
    #[error("narinfo of `{0}` has no signature by a trusted key")]
    Unsigned(StorePath),
}

impl schema::Transient for Error {
    /// Returns whether the operation may succeed if retried: a transient request to locket, a
    /// fetch ([`Error::Fetch`]), or a build whose derivation is not copied yet
    /// ([`Error::Uncopied`]).
    fn is_transient(&self) -> bool {
        match self {
            Error::Locket(error) => error.is_transient(),
            Error::Fetch(_) | Error::Uncopied(_) => true,
            Error::Exited(_) | Error::Invalid { .. } | Error::Uncached(_) | Error::Unsigned(_) => {
                false
            }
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

impl From<Error> for SwitchError {
    /// Converts the error of a switch step into the failure that ended the switch.
    fn from(error: Error) -> SwitchError {
        match error {
            Error::Locket(error) => SwitchError::Rejected(error.to_string()),
            Error::Exited(exited) => SwitchError::Exited(exited),
            Error::Invalid { what, value } => SwitchError::Unreadable {
                what: what.to_owned(),
                printed: value,
            },
            Error::Fetch(error) => SwitchError::from(*error),
            Error::Uncached(path) => SwitchError::Uncached { path },
            error @ (Error::Uncopied(_) | Error::Unsigned(_)) => {
                SwitchError::Rejected(error.to_string())
            }
        }
    }
}

impl From<Error> for BuildError {
    /// Converts the error into the failure that ended a build.
    fn from(error: Error) -> BuildError {
        match error {
            error @ (Error::Locket(_)
            | Error::Uncached(_)
            | Error::Uncopied(_)
            | Error::Unsigned(_)) => BuildError::Rejected(error.to_string()),
            Error::Exited(exited) => BuildError::Exited(exited),
            Error::Invalid { what, value } => BuildError::Unreadable {
                what: what.to_owned(),
                printed: value,
            },
            Error::Fetch(error) => BuildError::from(*error),
        }
    }
}

/// The result of running a program or reading nix's output.
pub type Result<T, E = Error> = std::result::Result<T, E>;
