//! Blobs: content named by its BLAKE3 hash.
//!
//! `blob` serves `locket:blobstore` on each host's store. A container is a topic, and an object an
//! event of it, by the object's name, whose value is an [`Object`]: the blob the name is bound to.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// The container of built components, by file name. `nix` writes each it builds, and the
/// declaration names one by its [`Object`].
pub const COMPONENT: &str = "locket:component@1";

/// The BLAKE3 hash of a blob's content.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    /// Returns the hash of `content`.
    pub fn of(content: &[u8]) -> Hash {
        Hash(*blake3::hash(content).as_bytes())
    }
}

impl fmt::Display for Hash {
    /// Writes the hash as 64 hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({self})")
    }
}

impl FromStr for Hash {
    type Err = Error;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash> {
        let invalid = || Error::Reject(format!("invalid hash `{s}`"));
        if s.len() != 64 || !s.is_ascii() {
            return Err(invalid());
        }
        let mut hash = [0; 32];
        for (byte, digits) in hash.iter_mut().zip(s.as_bytes().chunks(2)) {
            let digits = std::str::from_utf8(digits).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(digits, 16).map_err(|_| invalid())?;
        }
        Ok(Hash(hash))
    }
}

/// The blob an object's name is bound to: the value of a container's event.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct Object {
    /// The BLAKE3 hash of the content.
    pub hash: Hash,
    /// The content's length in bytes.
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_hash_is_written_and_parsed() {
        let hash = Hash::of(b"locket");
        assert_eq!(hash.to_string().parse::<Hash>(), Ok(hash));
        assert!("00".parse::<Hash>().is_err());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Hash dd4363a16c5b5741
            Object 9475fc3b96060951
        "#]]
        .assert_eq(&schemas!(Hash, Object));
    }
}
