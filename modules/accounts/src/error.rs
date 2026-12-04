//! [`Error`]: why `accounts/`, a host's `google-cloud` table, or what the locket requires is
//! refused.

use std::path::PathBuf;

/// Why `accounts/`, a host's `google-cloud` table, or what the locket requires is refused.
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
    /// An account's file breaks its provider's grammar.
    #[error("failed to parse `accounts/{provider}/{account}.toml`")]
    File {
        /// The provider's name.
        provider: &'static str,
        /// The account.
        account: String,
        /// What the grammar refused.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A host's `machine` of kind `google-cloud` breaks its grammar.
    #[error("failed to parse the `google-cloud` table of {owner}")]
    Table {
        /// The host, as ``host `<name>` ``.
        owner: String,
        /// What the grammar refused.
        #[source]
        source: toml::de::Error,
    },
    /// A host's `google-cloud` table names a project `accounts/` does not declare.
    #[error("unknown project `{project}` of {owner} in `accounts/google-cloud/`")]
    Project {
        /// What names it, as ``host `<name>` ``.
        owner: String,
        /// The project.
        project: String,
    },
    /// What the locket requires cannot be held as stated: two hosts require one name, a record
    /// claims another host's name, or Compute Engine or Cloud Storage refuses a name.
    #[error("{0}")]
    Required(String),
    /// No host's machine runs in a project of `accounts/google-cloud/`, and no project names a
    /// billing export.
    #[error("no Google Cloud project to read")]
    NoProject,
}

impl Error {
    /// Returns whether the same call can succeed later: never, as each is the declaration's.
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
