//! The crate's error, one variant per failure: a malformed name, id or root seed file, sealed bytes
//! that fail authentication, a signature that fails to verify, persisted bytes of an unknown
//! version or that fail to decode, a missing systemd credentials directory, and a failed read or
//! write.

use std::path::PathBuf;

use crate::name::MAX_LEN;

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The text breaks the DNS label grammar.
    #[error(
        "expected a DNS label of a lowercase letter, then lowercase letters, digits and dashes, \
         ending on a letter or a digit, at most {MAX_LEN} characters, found `{found}`"
    )]
    Name {
        /// The text offered as a name.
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
    /// The SSH signature fails to verify as this id's under this namespace.
    ///
    /// A signature by another key, one under another namespace, and one over other bytes are one
    /// refusal; the source names which check failed.
    #[error(
        "expected an SSH signature by this id under namespace `{namespace}`, found one that does not verify"
    )]
    Signature {
        /// The namespace the signature was verified under.
        namespace: String,
        /// What ssh-key's verification refused.
        source: ssh_key::Error,
    },
    /// The bytes are a version of a persisted format newer than this crate reads.
    #[error("expected {format} of version {latest} or older, found version {found}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The latest version this crate reads.
        latest: u32,
    },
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
