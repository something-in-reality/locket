//! [`Prefix`]: the prefix of one consumer's tags in a blob store.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use iroh_blobs::Hash;
use iroh_blobs::api::Tag;

use crate::error::{Error, Result};

/// What ends a prefix, between a consumer's segment and a hash.
const SEPARATOR: char = '/';

/// The prefix of the tags one consumer of a blob store keeps, as iroh-blobs lists and deletes
/// tags by prefix: one segment, such as `closure`, which the type ends with `/`. `Display` writes
/// `closure/`, and the consumer's tag of a hash is `closure/<hash>`.
///
/// A segment is non-empty and holds no `/`, so no prefix starts with another: the tags
/// [`Store::tag`](crate::Store::tag) lists and removes under a prefix are that consumer's alone.
///
/// # Examples
///
/// ```
/// use object::Prefix;
///
/// const MODELS: Prefix = Prefix::from_static("model");
/// assert_eq!(MODELS.to_string(), "model/");
/// assert_eq!("model".parse::<Prefix>()?, MODELS);
/// assert!("".parse::<Prefix>().is_err());
/// assert!("model/".parse::<Prefix>().is_err());
/// # Ok::<(), object::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prefix(Cow<'static, str>);

impl Prefix {
    /// Returns the prefix of the segment `segment`, a consumer's constant.
    ///
    /// # Panics
    ///
    /// When `segment` is empty or holds a `/`, at compile time for a constant.
    #[must_use]
    pub const fn from_static(segment: &'static str) -> Prefix {
        assert!(
            is_segment(segment),
            "expected a tag prefix of one segment, non-empty and without `/`"
        );
        Prefix(Cow::Borrowed(segment))
    }

    /// Returns the consumer's tag of `hash`: the prefix, then the hash.
    pub(crate) fn tag(&self, hash: Hash) -> Tag {
        Tag::from(format!("{self}{hash}"))
    }
}

/// Returns whether `segment` is one segment of a tag's name: non-empty, and without the
/// separator.
const fn is_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == SEPARATOR as u8 {
            return false;
        }
        index += 1;
    }
    !bytes.is_empty()
}

impl FromStr for Prefix {
    type Err = Error;

    /// Reads `segment` as a prefix.
    ///
    /// # Errors
    ///
    /// [`Error::Prefix`] when `segment` is empty or holds a `/`.
    fn from_str(segment: &str) -> Result<Self> {
        if !is_segment(segment) {
            return Err(Error::Prefix {
                found: segment.to_owned(),
            });
        }
        Ok(Prefix(Cow::Owned(segment.to_owned())))
    }
}

impl fmt::Display for Prefix {
    /// Writes the segment and the separator that ends it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{SEPARATOR}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A prefix is one segment: each text that is empty, ends in the separator, or holds one
    // within, which would list another consumer's tags, is refused by name.
    #[test]
    fn prefix_is_one_segment() {
        for refused in ["", "/", "closure/", "/closure", "closure/system"] {
            let parsed = refused.parse::<Prefix>();
            assert!(
                matches!(&parsed, Err(Error::Prefix { found }) if found == refused),
                "{refused:?}: {parsed:?}"
            );
        }
        let closure: Prefix = "closure".parse().expect("a prefix");
        assert_eq!(closure, Prefix::from_static("closure"));
        assert_eq!(closure.to_string(), "closure/");
    }

    // A tag's name is the prefix, its separator, then the hash's hex.
    #[test]
    fn tag_is_the_prefix_then_the_hash() {
        let hash = Hash::from_bytes([0xab; 32]);
        let tag = Prefix::from_static("closure").tag(hash);
        assert_eq!(tag, Tag::from(format!("closure/{}", "ab".repeat(32))));
    }

    // A constant prefix of other than one segment fails where it is made.
    #[test]
    #[should_panic(expected = "expected a tag prefix of one segment")]
    fn static_prefix_of_two_segments_panics() {
        let _ = Prefix::from_static(std::hint::black_box("closure/system"));
    }
}
