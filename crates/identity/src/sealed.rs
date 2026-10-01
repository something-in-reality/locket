//! [`Sealed`]: bytes sealed under a seed. AES-256-SIV (RFC 5297) in its deterministic mode, each
//! part of the associated data one S2V header, persisted as a postcard enum whose variant is the
//! version.

use std::fmt;

use aes_siv::KeyInit;
use aes_siv::siv::Aes256Siv;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::encoding::{self, Format};
use crate::error::{Error, Result};

/// Bytes sealed under a seed: AES-256-SIV ciphertext bound to a list of associated data parts.
///
/// [`Seed::seal`](crate::Seed::seal) returns one, and [`Seed::open`](crate::Seed::open)
/// authenticates and decrypts it. [`Sealed::to_bytes`] writes the persisted form and
/// `TryFrom<&[u8]>` reads it back. One seed, one list of associated data parts and one plaintext
/// seal to one value. Serde writes the persisted form in standard base64.
///
/// # Examples
///
/// ```
/// use identity::{Root, Sealed, Seed};
///
/// let root = Seed::<Root>::generate();
/// let sealed = root.seal(&[b"users/dyl/.netrc.secret"], b"hunter2");
///
/// let read = Sealed::try_from(sealed.to_bytes().as_slice())?;
/// assert_eq!(read, sealed);
/// assert_eq!(*root.open(&[b"users/dyl/.netrc.secret"], &read)?, b"hunter2");
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Sealed(Persisted);

/// Sealed bytes as written; the variant is the version.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Persisted {
    /// The RFC 5297 output: the 16-byte synthetic IV, then the ciphertext.
    V1(Vec<u8>),
}

impl Format for Persisted {
    const NAME: &'static str = "sealed bytes";
    const LATEST: u32 = 1;
}

impl Sealed {
    /// Seals `plaintext` under `key`, each part of `aad` one S2V header.
    pub(crate) fn seal(key: &[u8; 64], aad: &[&[u8]], plaintext: &[u8]) -> Self {
        let ciphertext = Aes256Siv::new(key.into())
            .encrypt(aad, plaintext)
            .expect("RFC 5297's S2V takes at most 126 associated data parts");
        Sealed(Persisted::V1(ciphertext))
    }

    /// Returns the plaintext sealed under `key` with `aad`, decrypted in place inside the returned
    /// buffer.
    pub(crate) fn open(&self, key: &[u8; 64], aad: &[&[u8]]) -> Result<Zeroizing<Vec<u8>>> {
        let Sealed(Persisted::V1(ciphertext)) = self;
        let mut plaintext = Zeroizing::new(ciphertext.clone());
        Aes256Siv::new(key.into())
            .decrypt_in_place(aad, &mut *plaintext)
            .map_err(|_| Error::Open)?;
        Ok(plaintext)
    }

    /// Returns the persisted form: the version, then the RFC 5297 output.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        encoding::encode(&self.0)
    }
}

impl TryFrom<&[u8]> for Sealed {
    type Error = Error;

    /// Decodes the bytes [`Sealed::to_bytes`] writes.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version newer than this crate reads, and
    /// [`Error::Decode`] when they fail to decode or differ from the encoding of the value they
    /// decode to.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        encoding::decode(bytes).map(Sealed)
    }
}

impl Serialize for Sealed {
    /// Writes the persisted form in standard base64.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(self.to_bytes()))
    }
}

impl<'de> Deserialize<'de> for Sealed {
    /// Reads the persisted form in standard base64.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        let bytes = STANDARD
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)?;
        Sealed::try_from(bytes.as_slice()).map_err(serde::de::Error::custom)
    }
}

impl fmt::Debug for Sealed {
    /// Writes the ciphertext's length and elides its bytes: `Sealed { len: 52, .. }`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Sealed(Persisted::V1(ciphertext)) = self;
        f.debug_struct("Sealed")
            .field("len", &ciphertext.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;
    use crate::fixture;
    use crate::level::{Host, Root};
    use crate::seed::Seed;

    const SOURCE: &[u8] = b"users/dyl/.netrc.secret";
    const DESTINATION: &[u8] = b"/home/dyl/.netrc";
    const PLAINTEXT: &[u8] = b"machine example.com password hunter2";

    // The host `dev-3` in cluster `dev` under the known-answer root.
    fn known_host() -> Seed<Host> {
        fixture::known_root()
            .child(&"dev".parse().expect("a DNS label"))
            .child(&"dev-3".parse().expect("a DNS label"))
    }

    // Returns `aad` as the parts `seal` and `open` take.
    fn parts(aad: &[Vec<u8>]) -> Vec<&[u8]> {
        aad.iter().map(Vec::as_slice).collect()
    }

    // Reads `bytes` as sealed bytes and opens them under `seed` with `aad`.
    fn open(seed: &Seed<Root>, aad: &[Vec<u8>], bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        seed.open(&parts(aad), &Sealed::try_from(bytes)?)
    }

    // The vectors are computed with independent BLAKE3 and AES-SIV implementations (Python's
    // `blake3` and `cryptography`) and framed as `Persisted::V1` by hand.
    #[test]
    fn sealed_bytes_match_the_known_answer() {
        let host = known_host();
        let one = host.seal(&[SOURCE], PLAINTEXT);
        assert_eq!(
            hex::encode(one.to_bytes()),
            "0034e0e01d9d3ee9f781e03f039c33daf9d1ef156b72dd414b70b0d0a2b354e94a5bc10aaf0e915655\
             49fdf3e0f880e6039382af839a"
        );
        let two = host.seal(&[SOURCE, DESTINATION], PLAINTEXT);
        assert_eq!(
            hex::encode(two.to_bytes()),
            "00341f3c096d674df6cb6246279e92b540778b8000941d21d404c1e6203b6b462df967fa443db0fa6e\
             b45713b4e8cf07c6f945814add"
        );
        let opened = host.open(&[SOURCE], &one).expect("one part opens");
        assert_eq!(*opened, PLAINTEXT);
        let opened = host
            .open(&[SOURCE, DESTINATION], &two)
            .expect("two parts open");
        assert_eq!(*opened, PLAINTEXT);
    }

    #[test]
    fn unknown_version_is_refused_by_number() {
        let bytes = fixture::seed::<Root>([7; 32])
            .seal(&[SOURCE], PLAINTEXT)
            .to_bytes();
        let newer = [&[0x01], &bytes[1..]].concat();
        let refusal = Sealed::try_from(newer.as_slice()).expect_err("version 2");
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
            "expected sealed bytes of version 1 or older, found version 2"
        );
    }

    // The variant index 0 as a two-byte varint decodes to the same value; only the shortest
    // encoding, which `to_bytes` writes, is accepted.
    #[test]
    fn overlong_encoding_is_refused() {
        let bytes = fixture::seed::<Root>([7; 32])
            .seal(&[SOURCE], PLAINTEXT)
            .to_bytes();
        let overlong = [&[0x80, 0x00], &bytes[1..]].concat();
        let refusal = Sealed::try_from(overlong.as_slice()).expect_err("an overlong varint");
        assert!(matches!(refusal, Error::Decode { .. }), "{refusal}");
    }

    #[test]
    fn debug_writes_the_length_alone() {
        let sealed = known_host().seal(&[SOURCE], PLAINTEXT);
        assert_eq!(format!("{sealed:?}"), "Sealed { len: 52, .. }");
    }

    proptest! {
        #[test]
        fn seal_round_trips_deterministically(
            root in any::<[u8; 32]>(),
            aad in vec(vec(any::<u8>(), 0..32), 0..4),
            plaintext in vec(any::<u8>(), 0..256),
        ) {
            let seed = fixture::seed::<Root>(root);
            let sealed = seed.seal(&parts(&aad), &plaintext);
            prop_assert_eq!(&sealed, &seed.seal(&parts(&aad), &plaintext));
            let read = Sealed::try_from(sealed.to_bytes().as_slice()).expect("the bytes decode");
            prop_assert_eq!(&read, &sealed);
            prop_assert_eq!(&*seed.open(&parts(&aad), &read).expect("the seal opens"), &plaintext);
        }

        #[test]
        fn flipped_bit_fails_to_open(
            root in any::<[u8; 32]>(),
            aad in vec(vec(any::<u8>(), 0..32), 0..4),
            plaintext in vec(any::<u8>(), 0..256),
            index in any::<Index>(),
            bit in 0..8u8,
        ) {
            let seed = fixture::seed::<Root>(root);
            let mut bytes = seed.seal(&parts(&aad), &plaintext).to_bytes();
            let index = index.index(bytes.len());
            bytes[index] ^= 1 << bit;
            prop_assert!(open(&seed, &aad, &bytes).is_err());
        }

        #[test]
        fn truncated_or_extended_bytes_fail_to_open(
            root in any::<[u8; 32]>(),
            aad in vec(vec(any::<u8>(), 0..32), 0..4),
            plaintext in vec(any::<u8>(), 0..256),
            cut in any::<Index>(),
            suffix in vec(any::<u8>(), 1..16),
        ) {
            let seed = fixture::seed::<Root>(root);
            let bytes = seed.seal(&parts(&aad), &plaintext).to_bytes();
            prop_assert!(open(&seed, &aad, &bytes[..cut.index(bytes.len())]).is_err());
            prop_assert!(open(&seed, &aad, &[bytes.as_slice(), &suffix].concat()).is_err());
        }

        #[test]
        fn other_associated_data_fails_to_open(
            root in any::<[u8; 32]>(),
            aad in vec(vec(any::<u8>(), 0..32), 0..4),
            other in vec(vec(any::<u8>(), 0..32), 0..4),
            plaintext in vec(any::<u8>(), 0..256),
        ) {
            prop_assume!(aad != other);
            let seed = fixture::seed::<Root>(root);
            let sealed = seed.seal(&parts(&aad), &plaintext);
            prop_assert!(matches!(seed.open(&parts(&other), &sealed), Err(Error::Open)));
        }

        // Each part is its own header: the same bytes split at another point, or joined into one
        // part, bind other data.
        #[test]
        fn associated_data_parts_are_framed(
            root in any::<[u8; 32]>(),
            joined in vec(any::<u8>(), 1..32),
            one in any::<Index>(),
            two in any::<Index>(),
            plaintext in vec(any::<u8>(), 0..64),
        ) {
            let (one, two) = (one.index(joined.len() + 1), two.index(joined.len() + 1));
            prop_assume!(one != two);
            let seed = fixture::seed::<Root>(root);
            let sealed = seed.seal(&[&joined[..one], &joined[one..]], &plaintext);
            let resplit = seed.open(&[&joined[..two], &joined[two..]], &sealed);
            prop_assert!(matches!(resplit, Err(Error::Open)));
            prop_assert!(matches!(seed.open(&[&joined], &sealed), Err(Error::Open)));
        }

        #[test]
        fn other_seed_fails_to_open(
            root in any::<[u8; 32]>(),
            other in any::<[u8; 32]>(),
            aad in vec(vec(any::<u8>(), 0..32), 0..4),
            plaintext in vec(any::<u8>(), 0..256),
        ) {
            prop_assume!(root != other);
            let sealed = fixture::seed::<Root>(root).seal(&parts(&aad), &plaintext);
            let opened = fixture::seed::<Root>(other).open(&parts(&aad), &sealed);
            prop_assert!(matches!(opened, Err(Error::Open)));
        }
    }
}
