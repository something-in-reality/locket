//! The content hash: the algorithm, then the digest. The algorithm is carried,
//! so a second one is a schema change and never a guess at the digest's
//! length.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The algorithm every hash in the grammar is written under, and the separator
/// that carries it.
const PREFIX: &str = "blake3-";

/// A content hash: the algorithm and its digest. `blake3-` and 64 lowercase
/// hex characters as the lock writes it, the 32 bytes themselves once parsed.
///
/// One text per value: an uppercase digest is refused where it is written
/// rather than parsed into a value that renders as another text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hash([u8; 32]);

impl Hash {
    /// Returns the content address of `bytes`, which is what a sealed blob is
    /// committed, ingested and fetched under.
    ///
    /// # Examples
    ///
    /// ```
    /// use protocol::Hash;
    ///
    /// let address = Hash::new(b"a sealed blob");
    /// assert_eq!(address, address.to_string().parse()?);
    /// # Ok::<(), protocol::Error>(())
    /// ```
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        Hash(*blake3::hash(bytes).as_bytes())
    }

    /// Returns the digest itself.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Returns the hash a finished digest is: the address is the thirty-two bytes,
/// and every producer of one hands them over whole.
impl From<[u8; 32]> for Hash {
    fn from(digest: [u8; 32]) -> Self {
        Hash(digest)
    }
}

/// Returns the digest `bytes` are, refusing any other length.
///
/// A digest that arrives on the wire is parsed here before it keys anything:
/// bytes of another length name no digest, and an entry filed under them is
/// one no lookup can reach.
impl TryFrom<&[u8]> for Hash {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the bytes are not 32.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        let digest = <[u8; 32]>::try_from(bytes).map_err(|_| Error::Value {
            expected: "a 32-byte digest",
            found: format!("{} bytes", bytes.len()),
        })?;
        Ok(Hash(digest))
    }
}

impl FromStr for Hash {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is not `blake3-` and 64 lowercase hex
    /// characters.
    fn from_str(text: &str) -> Result<Self> {
        let mut bytes = [0u8; 32];
        let digest = text.strip_prefix(PREFIX).unwrap_or_default();
        let lowercase = !digest.bytes().any(|b| b.is_ascii_uppercase());
        if !lowercase || hex::decode_to_slice(digest, &mut bytes).is_err() {
            return Err(Error::Value {
                expected: "`blake3-` and 64 lowercase hex characters",
                found: text.to_owned(),
            });
        }
        Ok(Hash(bytes))
    }
}

impl TryFrom<String> for Hash {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is not `blake3-` and 64 lowercase hex
    /// characters.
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

    // A digest of any other length names no digest, so it never keys a map a
    // lookup by 32 bytes could not reach.
    #[test]
    fn digest_of_another_length_is_refused_by_length() {
        let digest = Hash::new(b"a sealed blob");
        assert_eq!(
            Hash::try_from(digest.as_bytes().as_slice()).unwrap(),
            digest
        );
        let err = Hash::try_from([7u8; 31].as_slice())
            .unwrap_err()
            .to_string();
        assert_eq!(err, "expected a 32-byte digest, found `31 bytes`");
        assert!(Hash::try_from([0u8; 0].as_slice()).is_err());
    }

    #[test]
    fn hash_is_the_thirty_two_bytes_a_producer_finished_with() {
        let digest = [7u8; 32];
        assert_eq!(Hash::from(digest).as_bytes(), &digest);
    }

    #[test]
    fn hash_is_its_algorithm_and_its_digest() {
        let digest = "ab".repeat(32);
        let good = format!("{PREFIX}{digest}");
        assert_eq!(good.parse::<Hash>().unwrap().to_string(), good);
        for bad in ["blake3-ab", &format!("sha256-{digest}"), "", &digest] {
            assert!(bad.parse::<Hash>().is_err(), "{bad}");
        }
    }

    // One text per value: the uppercase spelling of a digest names the same
    // bytes and is not the spelling this crate writes, so it never parses.
    #[test]
    fn hash_is_written_in_lowercase_hex_alone() {
        let digest = "ab".repeat(32);
        let uppercase = format!("{PREFIX}{}", digest.to_uppercase());
        let err = uppercase.parse::<Hash>().expect_err(&uppercase).to_string();
        assert!(err.contains("64 lowercase hex characters"), "{err}");
        assert!(format!("BLAKE3-{digest}").parse::<Hash>().is_err());
    }
}
