//! [`Closure`], the hash a record names a closure by.

use std::fmt;
use std::str::FromStr;

use iroh_blobs::{Hash, HashAndFormat};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::error::{Error, Result};

/// A closure as a record names it: the BLAKE3 hash the blob store holds it under, which pins
/// every byte of the closure.
///
/// `Display` and `FromStr` use 64 lowercase hex characters; serde writes them in a text format
/// and the 32 bytes otherwise.
///
/// # Examples
///
/// ```
/// use control::Closure;
///
/// let closure = Closure::from([0x0e; 32]);
/// assert_eq!(closure.to_string(), "0e".repeat(32));
/// assert_eq!(closure.to_string().parse::<Closure>()?, closure);
/// assert_eq!(<[u8; 32]>::from(closure), [0x0e; 32]);
/// # Ok::<(), control::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Closure([u8; 32]);

impl Closure {
    /// Returns the closure as iroh-blobs content: the hash sequence a blob store keeps, fetches
    /// and awaits it by.
    ///
    /// # Examples
    ///
    /// ```
    /// use control::Closure;
    /// use iroh_blobs::Hash;
    ///
    /// let closure = Closure::from(Hash::from_bytes([0x0e; 32]));
    /// assert!(closure.content().format.is_hash_seq());
    /// assert_eq!(Closure::from(closure.content().hash), closure);
    /// ```
    #[must_use]
    pub fn content(self) -> HashAndFormat {
        HashAndFormat::hash_seq(Hash::from_bytes(self.0))
    }
}

impl From<Hash> for Closure {
    /// Returns the closure whose hash sequence is `hash`.
    fn from(hash: Hash) -> Self {
        Closure(*hash.as_bytes())
    }
}

impl From<[u8; 32]> for Closure {
    /// Returns the closure whose hash is `hash`.
    fn from(hash: [u8; 32]) -> Self {
        Closure(hash)
    }
}

impl From<Closure> for [u8; 32] {
    /// Returns the closure's hash.
    fn from(closure: Closure) -> Self {
        closure.0
    }
}

impl fmt::Display for Closure {
    /// Writes the hash's hex.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for Closure {
    /// Writes the hash's hex, as `Closure(…)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Closure({self})")
    }
}

impl FromStr for Closure {
    type Err = Error;

    /// Parses a hash's 64 hex characters.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not 64 hex characters.
    fn from_str(text: &str) -> Result<Self> {
        let mut hash = [0; 32];
        hex::decode_to_slice(text, &mut hash).map_err(|_| Error::Value {
            expected: "a build hash, 64 hex characters",
            found: text.to_owned(),
        })?;
        Ok(Closure(hash))
    }
}

impl Serialize for Closure {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.collect_str(self)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for Closure {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let text = String::deserialize(deserializer)?;
            text.parse().map_err(de::Error::custom)
        } else {
            <[u8; 32]>::deserialize(deserializer).map(Closure)
        }
    }
}
