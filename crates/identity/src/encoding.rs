//! [`Format`]: the versioned encoding of every persisted belmont value. A value is written as
//! postcard writes the variant of an enum holding it: the version, then the value.

use postcard::ser_flavors::Size;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// A persisted belmont format: a serde value written with postcard after its version.
///
/// A type implements it by naming itself, and names [`Format::VERSION`] once its shape changes.
/// [`Format::encode`] writes the version as postcard writes an enum's variant index, version 1 as
/// the byte `0`, and then postcard's encoding of the value. One value has one encoding:
/// [`Format::decode`] refuses every version but the type's by number, and accepts only the bytes
/// `encode` writes for the value it decodes to.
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

    /// The version the type writes and reads.
    const VERSION: u32 = 1;

    /// Returns the encoding of `self`: the version, then the value, written once into a buffer of
    /// its exact size.
    ///
    /// A credential's encoding holds a seed, and the single allocation keeps it in one buffer,
    /// which the caller zeroizes.
    fn encode(&self) -> Vec<u8> {
        let versioned = (Self::VERSION - 1, self);
        let size = postcard::serialize_with_flavor(&versioned, Size::default())
            .expect("postcard sizes a serde value");
        let mut bytes = vec![0; size];
        postcard::to_slice(&versioned, &mut bytes)
            .expect("postcard writes a value into a buffer its size");
        bytes
    }

    /// Decodes the bytes [`Format::encode`] writes.
    ///
    /// The re-encoding is compared in a zeroized buffer, since a credential's encoding holds a
    /// seed.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version other than the type's, and
    /// [`Error::Decode`] when they fail to decode or differ from the encoding of the value they
    /// decode to: trailing bytes and overlong varints.
    fn decode(bytes: &[u8]) -> Result<Self> {
        let refused = |source| Error::Decode {
            format: Self::NAME,
            source,
        };
        let (index, _) = postcard::take_from_bytes::<u32>(bytes).map_err(refused)?;
        if index != Self::VERSION - 1 {
            return Err(Error::Version {
                format: Self::NAME,
                found: index.saturating_add(1),
                latest: Self::VERSION,
            });
        }
        let (_, value): (u32, Self) = postcard::from_bytes(bytes).map_err(refused)?;
        if Zeroizing::new(Format::encode(&value)).as_slice() == bytes {
            Ok(value)
        } else {
            Err(refused(postcard::Error::DeserializeBadEncoding))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Pair {
        name: String,
        count: u32,
    }

    impl Format for Pair {
        const NAME: &'static str = "a pair";
    }

    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Renamed {
        name: String,
    }

    impl Format for Renamed {
        const NAME: &'static str = "a renamed pair";
        const VERSION: u32 = 2;
    }

    #[derive(Serialize)]
    enum Versions {
        V1(Pair),
        V2(Renamed),
    }

    // A format's bytes are those of its version's variant of an enum holding it.
    #[test]
    fn value_encodes_as_its_versions_variant_of_an_enum() {
        let pair = Pair {
            name: "dev".into(),
            count: 300,
        };
        let bytes = pair.encode();
        assert_eq!(bytes, b"\x00\x03dev\xac\x02");
        assert_eq!(
            bytes,
            postcard::to_allocvec(&Versions::V1(pair)).expect("an enum")
        );
        let renamed = Renamed { name: "dev".into() };
        assert_eq!(renamed.encode(), b"\x01\x03dev");
        assert_eq!(
            renamed.encode(),
            postcard::to_allocvec(&Versions::V2(renamed)).expect("an enum")
        );
    }

    // A type reads its own version alone: an older version is refused by number as a newer one is.
    #[test]
    fn other_version_is_refused_by_number() {
        let refusal = Renamed::decode(b"\x00\x03dev").expect_err("version 1");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 1,
                    latest: 2,
                    ..
                }
            ),
            "{refusal}"
        );
        assert_eq!(
            Renamed::decode(b"\x01\x03dev").expect("version 2"),
            Renamed { name: "dev".into() }
        );
    }

    #[test]
    fn newer_version_is_refused_by_number() {
        let refusal = Pair::decode(b"\x01\x03dev\x01").expect_err("version 2");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 2,
                    latest: 1,
                    ..
                }
            ),
            "{refusal}"
        );
        assert_eq!(
            refusal.to_string(),
            "expected a pair of version 1, found version 2"
        );
    }

    // The version as a two-byte varint, a count as an overlong varint, and a trailing byte each
    // decode to the value, and each is refused: only the bytes `encode` writes are accepted.
    #[test]
    fn noncanonical_bytes_are_refused() {
        for bytes in [
            b"\x80\x00\x03dev\x01".as_slice(),
            b"\x00\x03dev\x81\x00",
            b"\x00\x03dev\x01\x00",
            b"\x00\x03de",
        ] {
            let refusal = Pair::decode(bytes).expect_err("noncanonical bytes");
            assert!(matches!(refusal, Error::Decode { .. }), "{refusal}");
        }
    }
}
