//! The crate's error, one variant per failure: a malformed name, user name, id or root seed file,
//! sealed bytes that fail authentication, a signature that fails to verify, persisted bytes of an
//! unknown version or that fail to decode, a missing systemd credentials directory, and a failed
//! read or write.

use std::path::PathBuf;

use crate::name::{MAX_LEN, USER_NAME_MAX};

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The text breaks the DNS label grammar.
    #[error(
        "expected a DNS label of lowercase letters, digits and dashes, beginning and ending on a \
         letter or a digit, at most {MAX_LEN} characters, found `{found}`"
    )]
    Name {
        /// The text offered as a name.
        found: String,
    },
    /// The text breaks the user name grammar or names the superuser.
    #[error(
        "expected a user name of a lowercase letter or `_`, then lowercase letters, digits, `_` \
         and `-`, at most {USER_NAME_MAX} characters, other than `root`, found `{found}`"
    )]
    UserName {
        /// The text offered as a user name.
        found: String,
    },
    /// The text fails to parse as an endpoint id.
    #[error(
        "expected an endpoint id as 64 hex characters or 52 base32 characters, found `{found}`"
    )]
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
    #[error(
        "expected bytes sealed to this seed with this associated data, found bytes that do not open"
    )]
    Open,
    /// The bytes are a version of a persisted format other than those this build reads.
    #[error("expected {format} of version {expected}, found version {found}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The newest version this build reads.
        expected: u32,
    },
    /// The signature fails to verify: another key signed it, or it signs another endpoint's id.
    #[error("expected the cluster key's signature over the endpoint's id, found another signature")]
    Signature,
    /// The bytes fail to decode as a persisted format.
    ///
    /// postcard reports a field that fails to parse, such as a name or an endpoint id, as a
    /// generic serde error.
    #[error("expected {format}, found bytes that do not decode")]
    Decode {
        /// The format the bytes were read as.
        format: &'static str,
        /// What postcard refused.
        source: postcard::Error,
    },
    /// The environment lacks `$CREDENTIALS_DIRECTORY`.
    #[error(
        "expected $CREDENTIALS_DIRECTORY in the environment, found none; systemd sets it for a \
         unit that loads the `belmont` credential"
    )]
    CredentialsDirectory,
    /// A file failed to read or write.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
