//! The crate's [`Error`].

use std::path::PathBuf;

/// The result of an `identity` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `identity` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is not a value of the type it was parsed as.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// The type and its grammar.
        expected: &'static str,
        /// The text offered.
        found: String,
        /// What iroh's parse refused, for an endpoint id.
        source: Option<iroh_base::KeyParsingError>,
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
    /// Another version of belmont wrote the bytes.
    #[error(
        "{format} is version {found}, from {} belmont; this belmont reads version {expected}",
        if found > expected { "a newer" } else { "an older" }
    )]
    Version {
        /// The format the bytes were read as.
        format: &'static str,
        /// The version the bytes declare.
        found: u32,
        /// The version this belmont reads.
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
