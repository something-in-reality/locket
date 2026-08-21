//! The crate's one refusal: a blob this key and source do not open, and a
//! cache that does not read or write.

/// The result of a `secrets` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `secrets` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The blob does not open under this key and this source.
    ///
    /// A blob sealed for another seed, one presented under the wrong source, a
    /// truncated blob and a tampered blob are one refusal.
    #[error("expected a blob sealed to this seed and source, found one that does not open")]
    Open,
    /// The cache did not read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
