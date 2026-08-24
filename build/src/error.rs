//! The crate's one refusal: a declaration a build cannot be made from, and an
//! artifact a build cannot read.

/// The result of a `build` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `build` refuses.
///
/// The three of its own are the axis a caller paces on: a declaration is
/// broken until the repo moves, what a run produced may differ on the next
/// one, and a step of assembly names the write a filesystem refused.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The declaration states what a build cannot be made from.
    ///
    /// A layout whose partition is formatted for something else, a size the
    /// grammar does not spell, a host the lock does not declare.
    #[error("{0}")]
    Declared(String),
    /// What a run produced is not what a build reads.
    ///
    /// nix printing no store path, an attribute holding no UKI, an image
    /// whose parts do not fit.
    #[error("{0}")]
    Realised(String),
    /// A step of image assembly did not take what was written into it.
    ///
    /// The filesystems belmont lays into a disk region are not files, so an
    /// `io::Error` raised inside one names no path; the step names it.
    #[error("{step}")]
    Assembly {
        /// What was being written, as a fragment: `formatting the esp`.
        step: &'static str,
        /// What the write failed with.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A file did not read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// nix did not run, or ran and refused.
    #[error(transparent)]
    Nix(#[from] belmont_nix::Error),
    /// The lock does not answer for what is being built.
    #[error(transparent)]
    Lock(#[from] lock::Error),
    /// An argument document did not render.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Returns the refusal `statement` is, in [`Error::Declared`].
    pub(crate) fn declared(statement: impl Into<String>) -> Self {
        Error::Declared(statement.into())
    }

    /// Returns the refusal `statement` is, in [`Error::Realised`].
    pub(crate) fn realised(statement: impl Into<String>) -> Self {
        Error::Realised(statement.into())
    }

    /// Returns what maps a refusal raised writing `step` of an image into
    /// [`Error::Assembly`].
    pub(crate) fn assembly<E>(step: &'static str) -> impl FnOnce(E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        move |source| Error::Assembly {
            step,
            source: Box::new(source),
        }
    }
}
