//! Objects: content in the store of a host of the role `object`, named by its BLAKE3 hash.
//!
//! `object` serves `locket:blobstore` on every host. A container is a topic, and an object an
//! event of it, by the object's name, whose value is an [`Object`]: its content's hash, which
//! names it in the store ([`Object::key`]) and verifies it as it is read, and its size. A host of
//! the role `object` keeps the content the log names; any other host reads and writes it through
//! one, as [`Read`] and [`Write`] of `locket:object/object`.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::native::Request;
use crate::{Error, Result};

/// The interface of an `object` host's store, as a world names it.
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
    type Err = Error;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash> {
        let hash = blake3::Hash::from_hex(s);
        let hash = hash.map_err(|_| Error::Reject(format!("invalid hash `{s}`")))?;
        Ok(Hash(*hash.as_bytes()))
    }
}

/// The content an object's name is bound to: the value of a container's event.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct Object {
    /// The BLAKE3 hash of the content.
    pub hash: Hash,
    /// The content's length in bytes.
    pub size: u64,
}

impl Object {
    /// Returns the key the content is kept by in a store: `blake3/<hash>`.
    pub fn key(&self) -> String {
        key(&self.hash)
    }
}

/// Returns the key the content whose hash is `hash` is kept by in a store: `blake3/<hash>`.
pub fn key(hash: &Hash) -> String {
    format!("blake3/{hash}")
}

/// `read` of `locket:object/object`: the bytes `start` to `end` inclusive of the content whose
/// hash is `hash`, as the response's stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Read {
    /// The content's hash, as 64 hexadecimal digits.
    pub hash: String,
    /// The first byte.
    pub start: u64,
    /// The last byte; the content's end where it is past it.
    pub end: u64,
}

impl Request for Read {
    const INTERFACE: &'static str = INTERFACE;
    const FUNCTION: &'static str = "read";
    type Response = ();
}

/// `write` of `locket:object/object`: keeps the request's stream, and answers its hash, as 64
/// hexadecimal digits, and its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Write;

impl Request for Write {
    const INTERFACE: &'static str = INTERFACE;
    const FUNCTION: &'static str = "write";
    type Response = (String, u64);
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

    // An object is kept by its content's hash, so equal content is kept once.
    #[test]
    fn an_object_is_kept_by_its_hash() {
        let object = |content: &[u8]| Object {
            hash: Hash::of(content),
            size: 6,
        };
        assert_eq!(object(b"locket").key(), object(b"locket").key());
        assert_ne!(object(b"locket").key(), object(b"locker").key());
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
