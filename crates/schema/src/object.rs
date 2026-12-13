//! Objects: content in the store of a host with the role `object`, named by its BLAKE3 hash.
//!
//! `object` serves `locket:blobstore` on every host. A container is a topic, and an object is an
//! event of that topic, keyed by the object's name, whose value is an [`Object`]: the hash of its
//! content, which names the content in the store ([`Object::key`]) and verifies it when read, and
//! its size. A host with the role `object` stores the content referenced by the log; any other
//! host reads and writes content through such a host, with the [`Read`] and [`Write`] requests of
//! `locket:object/object`.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ParseError;

/// The interface of the store of an `object` host, as a world names it.
pub const INTERFACE: &str = "locket:object/object@1.0.0";

/// The BLAKE3 hash of an object's content.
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
        f.write_str(&blake3::Hash::from_bytes(self.0).to_hex())
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({self})")
    }
}

impl FromStr for Hash {
    type Err = ParseError;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash, ParseError> {
        let hash = blake3::Hash::from_hex(s);
        let hash = hash.map_err(|error| ParseError::new("hash", s).with_source(error))?;
        Ok(Hash(*hash.as_bytes()))
    }
}

/// The content bound to an object's name: the value of an event of a container.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct Object {
    /// The BLAKE3 hash of the content.
    pub hash: Hash,
    /// The length of the content in bytes.
    pub size: u64,
}

impl Object {
    /// Returns the key under which a store keeps the content: `blake3/<hash>`.
    pub fn key(&self) -> String {
        key(&self.hash)
    }
}

/// Returns the key under which a store keeps the content with hash `hash`: `blake3/<hash>`.
pub fn key(hash: &Hash) -> String {
    format!("blake3/{hash}")
}

include!(concat!(env!("OUT_DIR"), "/object.rs"));

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;

    use super::*;

    #[test]
    fn a_hash_is_written_as_64_hex_digits() {
        let hash = Hash::of(b"content");
        let text = hash.to_string();
        assert_eq!(text.len(), 64);
        assert_matches!(text.parse::<Hash>(), Ok(parsed) if parsed == hash);
        assert_matches!(text[..63].parse::<Hash>(), Err(ParseError { .. }));
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Hash dd4363a16c5b5741
            Object 9475fc3b96060951
            Read 2e550fea0b5c981c
            Write ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(Hash, Object, Read, Write));
    }
}
