use std::path::PathBuf;

use locket::schema;
use locket::schema::nix::StorePath;
use wasip3::filesystem::types::ErrorCode;

/// The error of a program, of what it prints, or of a request to locket.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Locket(#[from] locket::Error),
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
    #[error("{0}")]
    GivenUp(String),
    /// The program that switches the host stops at the same file.
    #[error("failed to read `{path}`: {error}; once it is removed, the host can switch again")]
    Unreadable { path: String, error: String },
}

impl schema::Transient for Error {
    fn is_transient(&self) -> bool {
        match self {
            Error::Locket(error) => error.is_transient(),
            Error::Fetch(_) | Error::Uncopied(_) => true,
            Error::Invalid { .. }
            | Error::Unbuilt(_)
            | Error::Unnamed(_)
            | Error::GivenUp(_)
            | Error::Unreadable { .. } => false,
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

/// Returns that `operation` on the file at `path` failed with `code`.
pub fn failed(operation: &'static str, path: impl Into<PathBuf>, code: ErrorCode) -> Error {
    Error::Locket(locket::Error::Filesystem {
        operation,
        path: path.into(),
        code,
    })
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
