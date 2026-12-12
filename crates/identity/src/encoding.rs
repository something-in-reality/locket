//! [`Format`], the versioned encoding of every persisted locket value.

use postcard::ser_flavors::Size;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// A persisted locket format: the version, then the value's postcard encoding.
///
/// An implementation names itself and states its [`Format::VERSION`] once its encoding changes.
/// The version is written as postcard writes an enum's variant index: version 1 is the byte `0`.
///
/// The encoding is canonical: a value has one encoding, and [`Format::decode`] accepts only that.
/// A build reads each format at its own version alone.
///
/// # Examples
///
/// ```
/// use identity::Format;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, PartialEq, Serialize, Deserialize)]
/// struct Greeting {
///     text: String,
/// }
///
/// impl Format for Greeting {
///     const NAME: &'static str = "a greeting";
/// }
///
/// let greeting = Greeting { text: "hello".into() };
/// assert_eq!(greeting.encode(), b"\x00\x05hello");
/// assert_eq!(Greeting::decode(b"\x00\x05hello")?, greeting);
/// assert!(Greeting::decode(b"\x01\x05hello").is_err());
/// # Ok::<(), identity::Error>(())
/// ```
pub trait Format: Serialize + DeserializeOwned {
    /// The format as an error names it: `"a credential"`.
    const NAME: &'static str;

    /// The version this build writes and reads.
    const VERSION: u32 = 1;

    /// Returns the encoding of `self`, in one buffer of its exact size.
    ///
    /// The single allocation keeps a credential's seed in one buffer, which the caller zeroizes.
    fn encode(&self) -> Vec<u8> {
        let versioned = (Self::VERSION - 1, self);
        let size = postcard::serialize_with_flavor(&versioned, Size::default())
            .expect("postcard sizes a serde value");
        let mut bytes = vec![0; size];
        postcard::to_slice(&versioned, &mut bytes)
            .expect("postcard writes a value into a buffer its size");
        bytes
    }

    /// Decodes a value from its encoding.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] if the bytes are of another version, and [`Error::Decode`] if they are
    /// not the encoding of a value.
    fn decode(bytes: &[u8]) -> Result<Self> {
        let refused = |source| Error::Decode {
            format: Self::NAME,
            source,
        };
        let (index, value) = postcard::take_from_bytes::<u32>(bytes).map_err(refused)?;
        let found = index.saturating_add(1);
        if found != Self::VERSION {
            return Err(Error::Version {
                format: Self::NAME,
                found,
                expected: Self::VERSION,
            });
        }
        let value = postcard::from_bytes(value).map_err(refused)?;
        if Zeroizing::new(Format::encode(&value)).as_slice() == bytes {
            Ok(value)
        } else {
            Err(refused(postcard::Error::DeserializeBadEncoding))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::fixture;
    use crate::{Root, Sealed};

    #[test]
    fn an_encoding_of_another_version_is_refused() {
        let mut bytes = fixture::seed::<Root>([7; 32]).seal(&[], b"value").encode();
        bytes[0] += 1;
        let read = Sealed::decode(&bytes);
        assert_matches!(
            read,
            Err(Error::Version {
                format: "sealed bytes",
                found: 2,
                expected: 1
            })
        );
    }
}
