//! The crate's [`Error`].

use std::path::PathBuf;

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is not a value of the type it was parsed as: a name or an id.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// The type and its grammar.
        expected: &'static str,
        /// The text offered.
        found: String,
        /// What iroh's parse refused, for an id.
        source: Option<iroh_base::KeyParsingError>,
    },
    /// The root seed file does not hold a seed.
    ///
    /// The message names the file alone.
    #[error("invalid key in `{}`: expected 64 hex characters", path.display())]
    Seed {
        /// The file the seed was read from.
        path: PathBuf,
    },
    /// The text does not write a seed.
    ///
    /// The message does not repeat the text.
    #[error("invalid key: expected 64 hex characters")]
    Hex,
    /// The words are not a root key.
    #[error("invalid words for a key")]
    Mnemonic(#[from] Mnemonic),
    /// The sealed bytes fail authentication under this seed and associated data.
    #[error("failed to open sealed bytes")]
    Open,
    /// The signature is not the key's over the message.
    #[error("failed to verify the signature")]
    Signature,
    /// Another version of locket wrote the bytes.
    #[error("unsupported version {found} of {format}: expected {expected}")]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The version this locket reads.
        expected: u32,
    },
    /// The credential is another level's: a component's read as a host's, or a host's as a
    /// component's.
    #[error("credential of level `{found}`, expected `{expected}`")]
    Level {
        /// The level the credential is of.
        found: String,
        /// The level it was read as.
        expected: &'static str,
    },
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

/// Why 24 words are not a root key's BIP-39 mnemonic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Mnemonic {
    /// A key is 24 words.
    #[error("{found} words, expected 24")]
    Count {
        /// The words given.
        found: usize,
    },
    /// A word is not on the BIP-39 English list.
    #[error("word {position} is not on the list")]
    Unknown {
        /// The word's place among the words, from 1.
        position: usize,
    },
    /// The last word does not match the others: a word is mistyped or out of place.
    #[error("the words fail their checksum")]
    Checksum,
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    // A decoding's source is postcard's refusal.
    #[test]
    fn a_decoding_has_postcards_refusal_as_its_source() {
        let error = crate::Credential::<crate::Host>::try_from(&[][..])
            .expect_err("no credential is empty");
        let source = error.source().expect("a decoding has a source");
        assert!(source.is::<postcard::Error>(), "{source}");
    }
}
