use std::path::PathBuf;

use locket::schema;
use locket::schema::nix::{Exited, StorePath};
use wasip3::filesystem::types::ErrorCode;

/// The error of a program, of what it prints, or of a request to locket.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Locket(locket::Error),
    #[error(transparent)]
    Exited(#[from] Exited),
    #[error("invalid {what}: `{value}`")]
    Invalid { what: &'static str, value: String },
    /// A copy changes nothing that the host runs, so it is made again.
    #[error("failed to fetch")]
    Fetch(#[source] Box<Error>),
    #[error("the build of `{0}` failed")]
    Unbuilt(StorePath),
    /// No output of the derivation is at the path that the declaration names beside it.
    #[error("the derivation does not build `{0}`")]
    Unnamed(StorePath),
    /// The command copies a derivation to the builder after the declaration is there, so the build
    /// is made again.
    #[error("derivation `{0}` is not in the store yet")]
    Uncopied(StorePath),
    #[error("activation failed: {0}")]
    Activation(String),
    /// The host runs this system, and not the one that it was to switch to.
    #[error("host is running `{0}` instead")]
    Runs(StorePath),
    #[error("{0}")]
    GivenUp(String),
}

impl schema::Transient for Error {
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
    fn from(error: schema::ParseError) -> Error {
        Error::Invalid {
            what: error.expected(),
            value: error.found().to_owned(),
        }
    }
}

impl From<locket::Error> for Error {
    fn from(error: locket::Error) -> Error {
        match error {
            locket::Error::Exited(exited) => Error::Exited(exited),
            error => Error::Locket(error),
        }
    }
}

impl From<schema::Error> for Error {
    fn from(error: schema::Error) -> Error {
        Error::Locket(error.into())
    }
}

impl From<postcard::Error> for Error {
    fn from(error: postcard::Error) -> Error {
        schema::Error::from(error).into()
    }
}

pub(crate) fn failed(operation: &'static str, path: impl Into<PathBuf>, code: ErrorCode) -> Error {
    Error::Locket(locket::Error::Filesystem {
        operation,
        path: path.into(),
        code,
    })
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
