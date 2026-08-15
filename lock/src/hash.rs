//! The content hash the grammar writes: the algorithm, then the digest. The
//! algorithm is carried, so a second one is a grammar change and never a guess
//! at the digest's length.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The algorithm every hash in the grammar is written under, and the separator
/// that carries it.
const PREFIX: &str = "blake3-";

/// A BLAKE3 digest: `blake3-` and 64 hex characters as the lock writes it, the
/// 32 bytes themselves once parsed.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hash([u8; 32]);

impl Hash {
    /// The content address of `bytes` — what a sealed blob is committed,
    /// ingested and fetched under.
    pub fn of(bytes: &[u8]) -> Self {
        Hash(*blake3::hash(bytes).as_bytes())
    }

    pub(crate) fn blake3(digest: &[u8; 32]) -> Self {
        Hash(*digest)
    }

    /// The digest itself.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// One length-prefixed field of a hash, under the prefix a content hash is
/// written with, so no pair of inputs hashes alike by running one field into
/// the next. The one spelling every hash in the crate is composed from.
pub(crate) fn field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

impl FromStr for Hash {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut bytes = [0u8; 32];
        let digest = text.strip_prefix(PREFIX).unwrap_or_default();
        if hex::decode_to_slice(digest, &mut bytes).is_err() {
            bail!(
                "`{text}` is no hash; a hash is `{PREFIX}` and 64 hex characters — re-author \
                 the lock, then re-run"
            );
        }
        Ok(Hash(bytes))
    }
}

impl TryFrom<String> for Hash {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<Hash> for String {
    fn from(hash: Hash) -> String {
        hash.to_string()
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(&format!("{PREFIX}{}", hex::encode(self.0)))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Hash").field(&self.to_string()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hash is its algorithm and its digest: the grammar carries what
    /// produced a value, and the text a hash renders to parses back to it.
    #[test]
    fn a_hash_is_its_algorithm_and_its_digest() {
        let digest = "ab".repeat(32);
        let good = format!("{PREFIX}{digest}");
        assert_eq!(good.parse::<Hash>().unwrap().to_string(), good);
        for bad in ["blake3-ab", &format!("sha256-{digest}"), "", &digest] {
            assert!(bad.parse::<Hash>().is_err(), "{bad}");
        }
    }
}
