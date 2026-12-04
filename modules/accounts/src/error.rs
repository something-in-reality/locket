//! [`Error`]: why `accounts/`, a table under the kind `google-cloud`, or what the locket requires
//! is refused.

use std::path::PathBuf;

/// Why `accounts/`, a table under the kind `google-cloud`, or what the locket requires is
/// refused.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// `accounts/` holds what its layout does not name: `<provider>/<account>.toml` and
    /// `<provider>/token.secret`.
    #[error("unexpected `{}` in `accounts/`", path.display())]
    Layout {
        /// The path, below `accounts/`.
        path: PathBuf,
    },
    /// A directory of `accounts/` names no provider.
    #[error("unknown provider `{provider}` in `accounts/`")]
    Provider {
        /// The directory's name.
        provider: String,
    },
    /// An account's file does not read as its provider's grammar.
    #[error("`accounts/{provider}/{account}.toml` does not read")]
    File {
        /// The provider's name.
        provider: &'static str,
        /// The account.
        account: String,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A table under the kind `google-cloud`, a host's `machine` or the locket's `bucket`, does
    /// not read as its grammar.
    #[error("the `google-cloud` table of `{owner}` does not read")]
    Table {
        /// The host, or `[locket] bucket`.
        owner: String,
        /// Why.
        #[source]
        source: toml::de::Error,
    },
    /// A table under the kind `google-cloud` names a project `accounts/` does not declare.
    #[error("project `{project}` of `{owner}` is not declared in `accounts/google-cloud/`")]
    Project {
        /// The host, or `[locket] bucket`.
        owner: String,
        /// The project.
        project: String,
    },
    /// What the locket requires cannot be held as stated: two hosts require one name, a record
    /// claims another host's name, or a name Compute or Cloud Storage would refuse.
    #[error("{0}")]
    Required(String),
    /// No Google Cloud project is used by a host or names its billing export.
    #[error("no Google Cloud project to read")]
    NoProject,
}

impl Error {
    /// Returns whether the same call can succeed later: never, each is the declaration's.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Layout { .. }
            | Error::Provider { .. }
            | Error::File { .. }
            | Error::Table { .. }
            | Error::Project { .. }
            | Error::Required(_)
            | Error::NoProject => false,
        }
    }
}

impl From<Error> for provider::Error {
    fn from(error: Error) -> Self {
        provider::Error::Refused {
            what: String::from("accounts"),
            source: Box::new(error),
        }
    }
}
