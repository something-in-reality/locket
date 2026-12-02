//! The crate's [`Error`].

use std::path::PathBuf;

use crate::name::{MAX_LEN, USER_NAME_MAX};

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is not a [`Name`](crate::Name).
    #[error(
        "invalid name `{found}`: must be a DNS label of lowercase letters, digits and `-`, \
         beginning and ending with a letter or digit, at most {MAX_LEN} characters"
    )]
    Name {
        /// The text offered as a name.
        found: String,
    },
    /// The text is not a [`UserName`](crate::UserName).
    #[error(
        "invalid user name `{found}`: must be a lowercase letter or `_`, then lowercase letters, \
         digits, `_` and `-`, at most {USER_NAME_MAX} characters, and not `root`"
    )]
    UserName {
        /// The text offered as a user name.
        found: String,
    },
    /// The text is not an endpoint id.
    #[error("invalid endpoint id `{found}`: must be 64 hex or 52 base32 characters")]
    Id {
        /// The text offered as an id.
        found: String,
        /// What iroh's parse refused.
        source: iroh_base::KeyParsingError,
    },
    /// The root seed file does not hold a seed.
    ///
    /// The message names the file alone.
    #[error("expected a root seed of 64 hex characters at {}", path.display())]
    Seed {
        /// The file the seed was read from.
        path: PathBuf,
    },
    /// The sealed bytes fail authentication under this seed and associated data.
    #[error("failed to open sealed bytes")]
    Open,
    /// The bytes are of a format version other than the one this build reads.
    #[error("unsupported version {found} of {format}: expected {expected}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The version this build reads.
        expected: u32,
    },
    /// The signature does not verify for this key and endpoint id.
    #[error("invalid signature over the endpoint id")]
    Signature,
    /// The bytes are not the canonical encoding of a value: no value encodes to them.
    #[error("failed to decode {format}")]
    Decode {
        /// The format the bytes were read as.
        format: &'static str,
        /// What postcard refused.
        source: postcard::Error,
    },
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
