//! [`Format`]: the versioned encoding of every persisted belmont value: the version, as postcard
//! writes an enum's variant index, then the value.

use postcard::ser_flavors::Size;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// A persisted belmont format: a serde value written with postcard after its version.
///
/// A type implements it by naming itself, and by stating its [`Format::VERSION`] once its
/// encoding changes. [`Format::encode`] writes the version as postcard writes an enum's variant
/// index, version 1 as the byte `0`, and then postcard's encoding of the value. One value has one
/// encoding at each version: [`Format::decode`] accepts only the bytes that version's `encode`
/// writes for the value it decodes to.
///
/// A belmont reads each format at its own version and the one before, as a Kubernetes component
/// works with the release before its own. A format whose encoding changes keeps the type of the
/// version before beside its own, itself a `Format`, and overrides
/// [`Format::decode_previous`] and [`Format::encode_previous`] with the conversions between the
/// two; [`Format::decode`] then reads both versions, and refuses every other by number.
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

    /// The version this build writes, and the newest it reads.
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

    /// Returns the encoding of `self` at the version before [`Format::VERSION`], which a belmont
    /// one version older reads: what the value holds that the version before can state. A format
    /// that keeps no version before writes its own.
    fn encode_previous(&self) -> Vec<u8> {
        self.encode()
    }

    /// Decodes `bytes`, which declare the version before [`Format::VERSION`], into the value this
    /// version holds of them. A format that keeps no version before refuses them by the version
    /// they declare.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] from a format that keeps no version before, and what the version
    /// before's own [`Format::decode`] refuses. Public as a trait member a format overrides.
    fn decode_previous(bytes: &[u8]) -> Result<Self> {
        let (index, _) =
            postcard::take_from_bytes::<u32>(bytes).map_err(|source| Error::Decode {
                format: Self::NAME,
                source,
            })?;
        Err(Error::Version {
            format: Self::NAME,
            found: index.saturating_add(1),
            expected: Self::VERSION,
        })
    }

    /// Decodes the bytes [`Format::encode`] writes, and those of the version before through
    /// [`Format::decode_previous`].
    ///
    /// The re-encoding is compared in a zeroized buffer, since a credential's encoding holds a
    /// seed.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version other than [`Format::VERSION`] and
    /// the one before it that the format keeps, and [`Error::Decode`] when they fail to decode
    /// or differ from the encoding of the value they decode to: trailing bytes and overlong
    /// varints.
    fn decode(bytes: &[u8]) -> Result<Self> {
        let refused = |source| Error::Decode {
            format: Self::NAME,
            source,
        };
        let (index, value) = postcard::take_from_bytes::<u32>(bytes).map_err(refused)?;
        let found = index.saturating_add(1);
        if Self::VERSION.checked_sub(1) == Some(found) {
            return Self::decode_previous(bytes);
        }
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
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Pair {
        name: String,
        count: u32,
    }

    impl Format for Pair {
        const NAME: &'static str = "a pair";
    }

    /// [`Pair`]'s second version: one field more.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Triple {
        name: String,
        count: u32,
        flag: bool,
    }

    impl Format for Triple {
        const NAME: &'static str = "a pair";
        const VERSION: u32 = 2;
    }

    /// [`Pair`]'s third version, which keeps the second beside it: a label more.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Labelled {
        name: String,
        count: u32,
        flag: bool,
        label: String,
    }

    impl Format for Labelled {
        const NAME: &'static str = "a pair";
        const VERSION: u32 = 3;

        fn encode_previous(&self) -> Vec<u8> {
            let previous = Triple {
                name: self.name.clone(),
                count: self.count,
                flag: self.flag,
            };
            previous.encode()
        }

        fn decode_previous(bytes: &[u8]) -> Result<Self> {
            let Triple { name, count, flag } = Triple::decode(bytes)?;
            Ok(Labelled {
                name,
                count,
                flag,
                label: String::new(),
            })
        }
    }

    // A format that keeps its version before reads both, writes either, and refuses the version
    // before that and the one after its own.
    #[test]
    fn format_reads_its_own_version_and_the_one_before() {
        let labelled = Labelled {
            name: "dev".into(),
            count: 300,
            flag: true,
            label: "x".into(),
        };
        assert_eq!(labelled.encode(), b"\x02\x03dev\xac\x02\x01\x01x");
        assert_eq!(
            Labelled::decode(&labelled.encode()).expect("its own version"),
            labelled
        );
        let previous = labelled.encode_previous();
        assert_eq!(previous, b"\x01\x03dev\xac\x02\x01");
        let read = Labelled::decode(&previous).expect("the version before");
        assert_eq!(
            read,
            Labelled {
                label: String::new(),
                ..labelled
            }
        );
        for (bytes, found) in [
            (b"\x00\x03dev\xac\x02".as_slice(), 1),
            (b"\x03\x03dev\xac\x02\x01\x01x", 4),
        ] {
            let refusal = Labelled::decode(bytes).expect_err("a version two away");
            assert!(
                matches!(refusal, Error::Version { found: version, expected: 3, .. } if version == found),
                "{refusal}"
            );
        }
        let refusal = Labelled::decode(b"\x01\x03dev\xac\x02\x01\x00").expect_err("trailing");
        assert!(matches!(refusal, Error::Decode { .. }), "{refusal}");
    }

    /// A format's versions as an enum of each, which postcard writes as the variant's index and
    /// then the value.
    #[derive(Serialize)]
    enum Versions {
        V1(Pair),
        V2(Triple),
    }

    // A format's bytes are those of its version's variant of an enum holding each version.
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
        let triple = Triple {
            name: "dev".into(),
            count: 300,
            flag: true,
        };
        let bytes = triple.encode();
        assert_eq!(bytes, b"\x01\x03dev\xac\x02\x01");
        assert_eq!(
            bytes,
            postcard::to_allocvec(&Versions::V2(triple)).expect("an enum")
        );
    }

    // A version other than the format's own is refused by number, newer or older, by a format
    // that keeps no version before.
    #[test]
    fn other_version_is_refused_by_number() {
        let refusal = Pair::decode(b"\x01\x03dev\x01").expect_err("version 2");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 2,
                    expected: 1,
                    ..
                }
            ),
            "{refusal}"
        );
        assert_eq!(
            refusal.to_string(),
            "expected a pair of version 1, found version 2"
        );
        let refusal = Triple::decode(b"\x00\x03dev\x01").expect_err("version 1");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 1,
                    expected: 2,
                    ..
                }
            ),
            "{refusal}"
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
