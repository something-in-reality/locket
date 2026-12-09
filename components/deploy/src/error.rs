//! [`Error`], why the locket's files do not evaluate, or their derivations are not published.

use locket::schema::deploy::{SecretFile, SecretName};

/// Why the locket's files do not evaluate, or their derivations are not published.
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
    /// `locket.toml` is refused.
    #[error("invalid `locket.toml`")]
    Manifest(#[source] manifest::Error),
    /// A component's `component.toml` is refused.
    #[error("invalid `component.toml` of `{component}`")]
    Requirements {
        /// The component.
        component: String,
        /// Why it is refused.
        #[source]
        source: manifest::Error,
    },
    /// A component's world does not resolve.
    #[error("the world of `{component}` does not resolve: {message}")]
    World {
        /// The component.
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
    /// A host's system, or a component, has no builder: no component on a host of the platform
    /// it is built on watches `locket:derivation@1`.
    #[error("no builder runs on the platform `{0}` is built on")]
    NoBuilder(locket::schema::Name),
    /// A host's service reads a secret no module of the host holds.
    #[error(
        "`{host}` reads the secret `{secret}`, which no module it takes holds: seal \
         `modules/<module>/<part>/secrets/{secret}.secret`"
    )]
    Unsealed {
        /// The host.
        host: locket::schema::Name,
        /// The secret.
        secret: SecretName,
    },
    /// A host reads a secret several files it may read it from hold.
    #[error("`{host}` reads the secret `{secret}`, which each of {} holds", .files.iter().map(|file| format!("`{file}`")).collect::<Vec<_>>().join(", "))]
    SealedTwice {
        /// The host.
        host: locket::schema::Name,
        /// The secret.
        secret: SecretName,
        /// The files that hold it.
        files: Vec<SecretFile>,
    },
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
