//! [`Error`]: what provisioning refuses or fails at.

use std::path::PathBuf;

/// What provisioning refuses or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file of an account breaks TOML or its provider's grammar.
    #[error("parsing {}", path.display())]
    Toml {
        /// The file, infra-relative.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// An account states what its provider forbids, or two resources name one object.
    #[error("{0}")]
    Declared(String),
    /// A provider's token fails to read as its credential.
    #[error("reading the {provider} token")]
    Token {
        /// The token's provider.
        provider: crate::Provider,
        /// What the provider's credential refused, with nothing of the token.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A change failed, and the pass stopped at its step: the later steps did not run.
    #[error("stopped at {step}{}", did_not_run(.rest))]
    Stopped {
        /// The step the failed change is of.
        step: String,
        /// The steps after it, which did not run.
        rest: Vec<String>,
    },
}

/// Returns the steps `rest` as the stop names them: `: <step>, <step> did not run`, or nothing.
fn did_not_run(rest: &[String]) -> String {
    if rest.is_empty() {
        String::new()
    } else {
        format!(": {} did not run", rest.join(", "))
    }
}

/// A provisioning result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Returns a refusal of the declaration, with `message` naming what was found and expected.
    pub(crate) fn declared(message: impl Into<String>) -> Error {
        Error::Declared(message.into())
    }
}
