//! The crate's one refusal: a value the wire carries that this belmont does
//! not read.

use std::fmt;

/// The result of reading a wire value.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `protocol` refuses.
///
/// The wire carries proto3's mandatory zero and whatever a later belmont
/// adds, so every reading of a field is a parse and every parse refuses here.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The value is not this crate's spelling of what the field carries.
    ///
    /// Every [`FromStr`](std::str::FromStr), [`TryFrom`] and
    /// [`Payload::parse`](crate::Payload::parse) refuses here, so a parse
    /// names what it wanted and what it was given.
    #[error("expected {expected}, found `{found}`")]
    Value {
        /// What the field carries when a belmont of this version wrote it.
        expected: &'static str,
        /// What was on the wire.
        found: String,
    },
    /// An endpoint field carries no ed25519 public key.
    #[error("expected an endpoint id in `{field}`")]
    Endpoint {
        /// The field the bytes came from.
        field: &'static str,
        /// What the key parse refused with.
        source: identity::KeyParsingError,
    },
    /// The bytes are not the message they were read as.
    #[error(transparent)]
    Decode(#[from] prost::DecodeError),
    /// The credential did not read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A name the credential carries is no name.
    #[error(transparent)]
    Identity(#[from] identity::Error),
    /// systemd handed this program no credentials directory.
    #[error("expected $CREDENTIALS_DIRECTORY in the environment, found none")]
    Boot,
}

impl Error {
    /// Returns the refusal a value that is not `expected` is.
    pub(crate) fn value(expected: &'static str, found: impl fmt::Display) -> Self {
        Error::Value {
            expected,
            found: found.to_string(),
        }
    }
}

/// A refusal and its causes, rendered for a wire field.
///
/// Two fields the log carries hold a rendered error: `Refusal.detail`, and
/// the words a build's own refusal puts on the `Output` topic. This is the
/// one spelling of that rendering, and it lives here because the wire is this
/// crate's. Everywhere else a refusal reaches `tracing` as a
/// `&dyn std::error::Error`, which walks the same chain into a structured
/// field.
///
/// The refusal, then each cause it names, separated by `: `.
/// [`std::error::Report`] is the same shape and is still unstable.
///
/// # Examples
///
/// ```
/// use protocol::Report;
///
/// let refusal = std::io::Error::other("the store is full");
/// assert_eq!(Report::from(&refusal).to_string(), "the store is full");
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Report<'a>(&'a (dyn std::error::Error + 'static));

impl<'a> Report<'a> {
    /// Returns the rendering of `error` and everything it names.
    #[must_use]
    pub fn new(error: &'a (dyn std::error::Error + 'static)) -> Self {
        Report(error)
    }
}

impl<'a, E: std::error::Error + 'static> From<&'a E> for Report<'a> {
    fn from(error: &'a E) -> Self {
        Report::new(error)
    }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut cause = self.0.source();
        while let Some(error) = cause {
            write!(f, ": {error}")?;
            cause = error.source();
        }
        Ok(())
    }
}
