//! The crate's error, one variant per failure: a malformed name, user name, id or root seed file,
//! sealed bytes that fail authentication, a signature that fails to verify, persisted bytes of an
//! unknown version or that fail to decode, and a failed read or write.

use std::path::PathBuf;

use crate::name::{MAX_LEN, USER_NAME_MAX};

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text breaks the DNS label grammar.
    #[error(
        "invalid name `{found}`: must be a DNS label of lowercase letters, digits and `-`, \
         beginning and ending with a letter or digit, at most {MAX_LEN} characters"
    )]
    Name {
        /// The text offered as a name.
        found: String,
    },
    /// The text breaks the user name grammar or names the superuser.
    #[error(
        "invalid user name `{found}`: must be a lowercase letter or `_`, then lowercase letters, \
         digits, `_` and `-`, at most {USER_NAME_MAX} characters, and not `root`"
    )]
    UserName {
        /// The text offered as a user name.
        found: String,
    },
    /// The text fails to parse as an endpoint id.
    #[error("invalid endpoint id `{found}`: must be 64 hex or 52 base32 characters")]
    Id {
        /// The text offered as an id.
        found: String,
        /// What iroh's parse refused.
        source: iroh_base::KeyParsingError,
    },
    /// The root seed file holds something other than 64 hex characters.
    ///
    /// The message names the file alone.
    #[error("expected a root seed of 64 hex characters at {}", path.display())]
    Seed {
        /// The file the seed was read from.
        path: PathBuf,
    },
    /// The sealed bytes fail authentication under this seed and associated data.
    ///
    /// Bytes sealed to another seed, bytes sealed with other associated data, and bytes changed
    /// after sealing are one refusal.
    #[error("failed to open sealed bytes")]
    Open,
    /// The bytes are a version of a persisted format other than those this build reads.
    #[error("unsupported version {found} of {format}: expected {expected}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The newest version this build reads.
        expected: u32,
    },
    /// The signature fails to verify: another key signed it, or it signs another endpoint's id.
    #[error("invalid signature over the endpoint id")]
    Signature,
    /// The bytes fail to decode as a persisted format.
    ///
    /// postcard reports a field that fails to parse, such as a name or an endpoint id, as a
    /// generic serde error.
    #[error("failed to decode {format}")]
    Decode {
        /// The format the bytes were read as.
        format: &'static str,
        /// What postcard refused.
        source: postcard::Error,
    },
    /// A file failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
