//! [`Error`], why running a program, or reading what nix wrote, failed.

use locket::schema;
use locket::schema::nix::{BuildError, Exited, SwitchError};

/// Why running a program, or reading what nix wrote, failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request of locket failed: a program did not start, or the log, a container or another
    /// host's store did not answer, or refused.
    #[error(transparent)]
    Locket(#[from] schema::Error),
    /// A program exited with a status other than 0.
    #[error(transparent)]
    Exited(#[from] Exited),
    /// A value nix wrote, or a setting that names one, does not parse.
    #[error("invalid {what}: `{value}`")]
    Invalid {
        /// What the value is.
        what: &'static str,
        /// The value.
        value: String,
    },
    /// The host's store did not take what it fetches: a substitution or an import failed. A
    /// fetch changes nothing the host runs, so it is taken again.
    #[error("not fetched")]
    Fetch(#[source] Box<Error>),
}

impl Error {
    /// Returns whether what failed may succeed if done again: a request of locket that may be
    /// sent again, and a fetch ([`Error::Fetch`]).
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Locket(error) => error.is_transient(),
            Error::Fetch(_) => true,
            Error::Exited(_) | Error::Invalid { .. } => false,
        }
    }
}

impl From<Error> for schema::Error {
    /// Returns `error` as a request answers it.
    fn from(error: Error) -> schema::Error {
        match error {
            Error::Locket(error) => error,
            error => schema::Error::of(&error, error.is_transient()),
        }
    }
}

impl From<postcard::Error> for Error {
    /// Returns a value that does not decode as a refused request of locket.
    fn from(error: postcard::Error) -> Error {
        Error::Locket(error.into())
    }
}

impl From<Error> for SwitchError {
    /// Returns the failure of a step of a switch that ended it.
    fn from(error: Error) -> SwitchError {
        match error {
            Error::Locket(error) => SwitchError::Rejected(error.to_string()),
            Error::Exited(exited) => SwitchError::Exited(exited),
            Error::Invalid { what, value } => SwitchError::Unreadable {
                what: what.to_owned(),
                printed: value,
            },
            Error::Fetch(error) => SwitchError::from(*error),
        }
    }
}

impl From<Error> for BuildError {
    /// Returns the failure of a build that ended it.
    fn from(error: Error) -> BuildError {
        match error {
            Error::Locket(error) => BuildError::Rejected(error.to_string()),
            Error::Exited(exited) => BuildError::Exited(exited),
            Error::Invalid { what, value } => BuildError::Unreadable {
                what: what.to_owned(),
                printed: value,
            },
            Error::Fetch(error) => BuildError::from(*error),
        }
    }
}

/// The result of running a program, or reading what nix wrote.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    // A fetch that failed is taken again, whatever failed; a program's failure alone is not.
    #[test]
    fn a_failed_fetch_is_transient_whatever_failed() {
        let exited = || {
            Error::Exited(Exited {
                program: "nix-store".into(),
                status: 1,
                output: "unable to download: HTTP error 503".into(),
            })
        };
        assert!(!exited().is_transient());
        assert!(Error::Fetch(Box::new(exited())).is_transient());
        let rejected = Error::Locket(schema::Error::Reject("failed".into()));
        assert!(!rejected.is_transient());
    }
}
