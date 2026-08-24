//! The crate's one refusal: text nix does not spell, and an answer belmont
//! does not read.

/// The result of a `belmont-nix` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `belmont-nix` refuses.
///
/// The two of its own are the axis a caller paces on: text is wrong until the
/// text changes, and an answer may differ on the next run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The text is not nix's spelling of a value.
    ///
    /// Every [`FromStr`](std::str::FromStr) and [`TryFrom`] the crate
    /// publishes refuses here, so a parse names what it wanted and what it was
    /// given.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// What nix spells at this position.
        expected: &'static str,
        /// The text that was offered.
        found: String,
    },
    /// nix ran, and answered something belmont does not read.
    ///
    /// A path nix cannot answer for, a build printing other than one store
    /// path, a run that delivered no exit status.
    #[error("{0}")]
    Answered(String),
    /// nix did not run, ran and refused, or was still running at the deadline
    /// its verb states.
    #[error(transparent)]
    Nix(#[from] proc::Error),
    /// nix printed something that is not the document it prints.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A store path nix printed is not one.
    #[error(transparent)]
    Protocol(#[from] protocol::Error),
}

impl Error {
    /// Returns the refusal `found` is, in [`Error::Value`].
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }

    /// Returns the refusal `statement` is, in [`Error::Answered`].
    pub(crate) fn answered(statement: impl Into<String>) -> Self {
        Error::Answered(statement.into())
    }
}
