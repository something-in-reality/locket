use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        expected: &'static str,
        found: String,
        source: Option<iroh_base::KeyParsingError>,
    },
    #[error("invalid key in `{}`: expected 64 hex characters", path.display())]
    Seed { path: PathBuf },
    #[error("invalid key: expected 64 hex characters")]
    Hex,
    #[error("invalid key words")]
    Mnemonic(#[from] Mnemonic),
    #[error("failed to decrypt sealed data")]
    Open,
    #[error("failed to verify signature")]
    Signature,
    #[error("unsupported version {found} of {format}: expected {expected}")]
    Version {
        format: &'static str,
        found: u32,
        expected: u32,
    },
    #[error("expected a `{expected}` credential, found `{found}`")]
    Level {
        found: String,
        expected: &'static str,
    },
    #[error("failed to decode {format}")]
    Decode {
        format: &'static str,
        source: postcard::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Mnemonic {
    #[error("expected 24 words, found {found}")]
    Count { found: usize },
    #[error("word {position} is not in the BIP-39 English word list")]
    Unknown { position: usize },
    #[error("checksum mismatch: a word is mistyped or out of order")]
    Checksum,
}
