//! What an image is called: its content. The name is the whole of what an
//! image is, so the same bytes stored twice are one artifact and nothing has
//! to remember which image a machine came from.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;

use anyhow::{Context, Result};
use sha2::{Digest as _, Sha256};

/// The prefix every image name carries, so a name is a legal identifier
/// wherever one is stored.
const PREFIX: &str = "belmont";

/// How much of the hash the name carries. A name has to start with a letter
/// and stay inside 63 characters — the tightest shape any store imposes — and
/// 128 bits inside that is a collision nobody will see.
const NAMED: usize = 16;

/// An assembled image's SHA-256.
#[derive(Clone, PartialEq, Eq)]
pub struct Digest([u8; 32]);

impl Digest {
    /// Hash the file at `path`: the artifact exactly as it is written to a
    /// device or uploaded.
    pub fn of(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("reading back {}", path.display()))?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash).with_context(|| format!("hashing {}", path.display()))?;
        Ok(Digest(hash.finalize().into()))
    }

    /// The name these bytes give the image.
    pub fn name(&self) -> String {
        format!("{PREFIX}-{}", hex::encode(&self.0[..NAMED]))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn digest(bytes: &[u8]) -> Digest {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        Digest::of(file.path()).unwrap()
    }

    /// The shape every store an image lands in will take: a lower-case token,
    /// opening with a letter, well inside 63 characters.
    #[test]
    fn a_name_is_an_identifier_anywhere() {
        let name = digest(b"an image").name();
        assert!(name.starts_with(|c: char| c.is_ascii_lowercase()), "{name}");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{name}"
        );
        assert!(name.len() <= 63, "{name}");
    }

    #[test]
    fn the_bytes_decide_the_name() {
        assert_eq!(digest(b"an image").name(), digest(b"an image").name());
        assert_ne!(digest(b"an image").name(), digest(b"another").name());
    }

    /// SHA-256, so a name can be checked against the artifact it names by
    /// anything that can hash a file.
    #[test]
    fn the_hash_is_the_one_every_tool_computes() {
        assert_eq!(
            format!("{:?}", digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
