//! The crate's [`Error`].

use std::path::PathBuf;

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The error type for `identity` operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is not a valid value of the type it was parsed as, a name or an id.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// The type and its grammar.
        expected: &'static str,
        /// The text that was parsed.
        found: String,
        /// The error from iroh's parser, for an id.
        source: Option<iroh_base::KeyParsingError>,
    },
    /// The root seed file does not contain a seed.
    ///
    /// The message names only the file.
    #[error("invalid key in `{}`: expected 64 hex characters", path.display())]
    Seed {
        /// The file the seed was read from.
        path: PathBuf,
    },
    /// The text is not a valid seed.
    ///
    /// The message does not repeat the text.
    #[error("invalid key: expected 64 hex characters")]
    Hex,
    /// The words are not a root key.
    #[error("invalid key words")]
    Mnemonic(#[from] Mnemonic),
    /// The sealed bytes fail authentication under this seed and associated data.
    #[error("failed to decrypt sealed data")]
    Open,
    /// The signature is not a valid signature of the message by the key.
    #[error("failed to verify signature")]
    Signature,
    /// The bytes were written by another version of locket.
    #[error("unsupported version {found} of {format}: expected {expected}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The version this locket reads.
        expected: u32,
    },
    /// The credential is of another level: a component credential read as a host credential, or
    /// the reverse.
    #[error("expected a `{expected}` credential, found `{found}`")]
    Level {
        /// The level the credential is of.
        found: String,
        /// The level it was read as.
        expected: &'static str,
    },
    /// The text is not standard base64.
    #[error("invalid base64 for {format}")]
    Base64 {
        /// The format the text was read as.
        format: &'static str,
    },
    /// The bytes are not the canonical encoding of any value.
    #[error("failed to decode {format}")]
    Decode {
        /// The format the bytes were read as.
        format: &'static str,
        /// The error from postcard.
        source: postcard::Error,
    },
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The reason a list of words is not the BIP-39 mnemonic of a root key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Mnemonic {
    /// The number of words is not 24.
    #[error("expected 24 words, found {found}")]
    Count {
        /// The number of words given.
        found: usize,
    },
    /// A word is not in the BIP-39 English word list.
    #[error("word {position} is not in the BIP-39 English word list")]
    Unknown {
        /// The position of the word, starting at 1.
        position: usize,
    },
    /// The checksum in the last word does not match the others: a word is mistyped or out of
    /// order.
    #[error("checksum mismatch: a word is mistyped or out of order")]
    Checksum,
}
