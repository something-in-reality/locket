//! The crate's one refusal: a name that is no label, and a seed file that
//! holds no seed.

use std::path::PathBuf;

use crate::name::MAX_LEN;

/// The result of an `identity` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses: a name the hierarchy cannot mint under, and a
/// root of trust that is not 32 bytes.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The text is no DNS label, so no level is minted under it.
    #[error(
        "expected a DNS label of a lowercase letter, then lowercase letters, digits and \
         dashes, at most {MAX_LEN} characters, found `{found}`"
    )]
    Name {
        /// The text that was offered as a name.
        found: String,
    },
    /// The file holds something other than 64 hex characters.
    ///
    /// The seed itself never reaches the message: a refusal names where it
    /// looked, not what it read.
    #[error("expected a 32-byte seed as 64 hex characters at {}", path.display())]
    Seed {
        /// Where the seed was read from.
        path: PathBuf,
    },
    /// A file did not read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
