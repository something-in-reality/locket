//! [`Digest`]: the twenty bytes that name a store path.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};

/// The twenty bytes that name a store path, written as 32 characters of nix's base32.
///
/// nix's base32 writes the last byte first, so digests order as their text does by comparing
/// their bytes from the last, as nix orders store paths.
///
/// # Examples
///
/// ```
/// use nix::Digest;
///
/// let digest: Digest = "7dcp118s2w5k5h55n3a8w8vyxyj1yyli".parse()?;
/// assert_eq!(digest.to_string(), "7dcp118s2w5k5h55n3a8w8vyxyj1yyli");
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 20]);

impl Digest {
    /// Returns the digest's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

impl Ord for Digest {
    /// Compares the bytes from the last, the order of the text.
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for Digest {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for Digest {
    type Err = Error;

    /// Parses 32 characters of nix's base32.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text is anything else.
    fn from_str(text: &str) -> Result<Self> {
        (text.len() == 32)
            .then(|| nix_base32::from_nix_base32(text))
            .flatten()
            .and_then(|bytes| <[u8; 20]>::try_from(bytes).ok())
            .map(Digest)
            .ok_or_else(|| Error::value("a store path digest of 32 nix base32 characters", text))
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&nix_base32::to_nix_base32(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Digests sort as their text sorts.
    #[test]
    fn digests_order_as_their_text() {
        let mut texts = [
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli",
            "il79s8ys8ajwkv27a4an2q9qmn8d27kn",
            "58v7xn9ywcikdi16z5fyi9m0rjyzyak1",
            "yj1wxm9hh8610iyzqnz75kvs6xl8j3my",
            "1xyp8fzvx6zbyy7q1ga1qczrmhjq7y1i",
            "hsl911bqqlwgw4y9b8wlaqhd2rq12srw",
            "7ivs6pay5p8878wmv7m9y1qxlap9jxxx",
            "0000000000000000000000000000000z",
            "z0000000000000000000000000000000",
        ];
        let mut digests: Vec<Digest> = texts
            .iter()
            .map(|text| text.parse().expect("a digest"))
            .collect();
        texts.sort_unstable();
        digests.sort();
        let sorted: Vec<String> = digests.iter().map(ToString::to_string).collect();
        assert_eq!(sorted, texts);
    }
}
