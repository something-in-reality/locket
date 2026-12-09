//! [`Error`], why the locket's files or an app do not evaluate, or their derivations are not
//! published.

/// Why the locket's files or an app do not evaluate, or their derivations are not published.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request of locket failed: a program did not start, or the log or a file did not answer.
    #[error(transparent)]
    Locket(#[from] locket::schema::Error),
    /// nix failed.
    #[error(transparent)]
    Nix(nix_store::Error),
    /// A file the evaluation reads is absent.
    #[error("`{0}` is missing")]
    Missing(String),
    /// An app's world does not resolve.
    #[error("the world of `{component}` does not resolve: {message}")]
    World {
        /// The app.
        component: String,
        /// What `wit-parser` reports.
        message: String,
    },
    /// nix names a directory outside the store.
    #[error("`{0}` is not a directory of the store")]
    Outside(String),
    /// What nix printed does not parse.
    #[error("invalid {what}: `{value}`")]
    Invalid {
        /// What the value is.
        what: &'static str,
        /// The value.
        value: String,
    },
    /// The locket's flake states no configuration of a host asked for.
    #[error("the locket's flake has no configuration `{0}`")]
    Unconfigured(String),
}

impl From<nix_store::Error> for Error {
    fn from(error: nix_store::Error) -> Error {
        match error {
            nix_store::Error::Locket(error) => Error::Locket(error),
            error => Error::Nix(error),
        }
    }
}

impl From<Error> for locket::schema::Error {
    /// Returns `retry` for a failure that may pass, and otherwise `reject` with what a person
    /// reads: the lines nix wrote last where nix failed, or the error followed by each of its
    /// sources.
    fn from(error: Error) -> locket::schema::Error {
        match error {
            Error::Locket(error) => error,
            Error::Nix(error) => locket::schema::Error::Reject(error.reason()),
            error => locket::schema::Error::Reject(locket::schema::Report::new(&error).to_string()),
        }
    }
}
