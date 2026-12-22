//! [`Sealed`], bytes sealed under a seed.

use std::fmt;

use aes_siv::KeyInit;
use aes_siv::siv::Aes256Siv;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};

/// Bytes sealed under a seed: AES-256-SIV (RFC 5297) ciphertext bound to a list of associated
/// data parts.
///
/// Created by [`Seed::seal`](crate::Seed::seal). Its [`Format`] is the version followed by the
/// RFC 5297 output, which is the 16-byte synthetic IV and the ciphertext. A human-readable serde
/// format, such as TOML, stores the `Format` bytes in standard base64.
///
/// # Examples
///
/// ```
/// use identity::{Format, Root, Sealed, Seed};
///
/// let root = Seed::<Root>::generate();
/// let sealed = root.seal(&[b"users/dyl/.netrc.secret"], b"hunter2");
///
/// let read = Sealed::decode(&sealed.encode())?;
/// assert_eq!(read, sealed);
/// assert_eq!(*root.open(&[b"users/dyl/.netrc.secret"], &read)?, b"hunter2");
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Sealed(Vec<u8>);

impl Format for Sealed {
    const NAME: &'static str = "sealed bytes";
}

impl Sealed {
    /// Seals `plaintext` under `key`, with each part of `aad` as a separate S2V header.
    pub(crate) fn seal(key: &[u8; 64], aad: &[&[u8]], plaintext: &[u8]) -> Self {
        let ciphertext = Aes256Siv::new(key.into())
            .encrypt(aad, plaintext)
            .expect("RFC 5297's S2V takes at most 126 associated data parts");
        Sealed(ciphertext)
    }

    /// Returns the plaintext sealed under `key` with `aad`, decrypted in place inside the returned
    /// buffer.
    pub(crate) fn open(&self, key: &[u8; 64], aad: &[&[u8]]) -> Result<Zeroizing<Vec<u8>>> {
        let Sealed(ciphertext) = self;
        let mut plaintext = Zeroizing::new(ciphertext.clone());
        Aes256Siv::new(key.into())
            .decrypt_in_place(aad, &mut *plaintext)
            .map_err(|_| Error::Open)?;
        Ok(plaintext)
    }
}

impl Serialize for Sealed {
    /// Writes the RFC 5297 output, or, in a human-readable format, the [`Format`] bytes in
    /// standard base64.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&STANDARD.encode(self.encode()))
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for Sealed {
    /// Reads the output of [`Sealed::serialize`].
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if !deserializer.is_human_readable() {
            return Vec::deserialize(deserializer).map(Sealed);
        }
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        let bytes = STANDARD
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)?;
        Sealed::decode(&bytes).map_err(serde::de::Error::custom)
    }
}

impl fmt::Debug for Sealed {
    /// Writes the length of the ciphertext and omits its bytes: `Sealed { len: 52, .. }`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Sealed(ciphertext) = self;
        f.debug_struct("Sealed")
            .field("len", &ciphertext.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::Index;

    use super::*;
    use crate::fixture;
    use crate::level::{Host, Root};
    use crate::seed::Seed;

    const SOURCE: &[u8] = b"users/dyl/.netrc.secret";
    const PLAINTEXT: &[u8] = b"machine example.com password hunter2";

    // The host `dev-3` in locket `dev` under the known-answer root.
    fn known_host() -> Seed<Host> {
        fixture::known_root()
            .child(&"dev".parse().expect("a DNS label"))
            .child(&"dev-3".parse().expect("a DNS label"))
    }

    // Returns `aad` as the slice of parts that `seal` and `open` take.
    fn parts(aad: &[Vec<u8>]) -> Vec<&[u8]> {
        aad.iter().map(Vec::as_slice).collect()
    }

    // Decodes `bytes` as sealed bytes and opens them under `seed` with `aad`.
    fn open(seed: &Seed<Root>, aad: &[Vec<u8>], bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        seed.open(&parts(aad), &Sealed::decode(bytes)?)
    }

    // The expected bytes were computed with Python's `blake3` and `cryptography` and framed by
    // hand as the version, the length and the RFC 5297 output. They pin the host's sealing key
    // context, so that no change can make an existing sealed file unreadable.
    #[test]
    fn sealed_bytes_are_the_known_answer() {
        const DESTINATION: &[u8] = b"/home/dyl/.netrc";
        let host = known_host();
        let one = host.seal(&[SOURCE], PLAINTEXT);
        assert_eq!(
            hex::encode(one.encode()),
            "00343e89eb749eadd28493885c54ce08be11dba2276609fe6bef9f56c4c2e81a3a60b8724e22435c\
             76f2ec9dd694e60937cc55a7d3b4"
        );
        let two = host.seal(&[SOURCE, DESTINATION], PLAINTEXT);
        assert_eq!(
            hex::encode(two.encode()),
            "00347fa5f93d7ea2ca271053e4ae11443f5f8b7c7ac1db9c05ebeeb4d1ad5e0700f549336bb6b20c\
             12ad19b88eb67d3821323717495b"
        );
        let opened = host.open(&[SOURCE, DESTINATION], &two);
        assert_eq!(*opened.expect("its seed and parts"), PLAINTEXT);
    }

    // The expected bytes were computed with Python's `blake3` and `cryptography`, framed as above.
    // They pin the root's sealing key context and the path a file is bound to, so that no change
    // can make a file `locket key seal` has written unreadable.
    #[test]
    fn a_file_sealed_to_the_root_is_the_known_answer() {
        const FILE: &[u8] = b"users/dyl/.netrc.secret";
        let root = fixture::known_root();
        let sealed = root.seal(&[FILE], b"hunter2");
        assert_eq!(
            hex::encode(sealed.encode()),
            "0017688316bd53faddf2f548dcf7a1b7a28670e9b824538250"
        );
        let opened = root.open(&[FILE], &sealed);
        assert_eq!(*opened.expect("its seed and path"), b"hunter2");
    }

    #[test]
    fn debug_writes_the_length_alone() {
        let sealed = known_host().seal(&[SOURCE], PLAINTEXT);
        assert_eq!(format!("{sealed:?}"), "Sealed { len: 52, .. }");
    }

    #[test]
    fn a_sealed_value_opens_only_under_its_seed_and_parts() {
        let sealed = known_host().seal(&[b"a", b"b"], PLAINTEXT);
        let opened = known_host().open(&[b"a", b"b"], &sealed);
        assert_eq!(*opened.expect("its seed and parts"), PLAINTEXT);
        let other = fixture::seed::<Host>([7; 32]);
        assert_matches!(other.open(&[b"a", b"b"], &sealed), Err(Error::Open));
        assert_matches!(known_host().open(&[b"ab"], &sealed), Err(Error::Open));
    }

    #[test]
    fn sealing_is_deterministic() {
        let sealed = known_host().seal(&[SOURCE], PLAINTEXT);
        assert_eq!(sealed, known_host().seal(&[SOURCE], PLAINTEXT));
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
            let read = Sealed::decode(&sealed.encode()).expect("the bytes decode");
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
            let mut bytes = seed.seal(&parts(&aad), &plaintext).encode();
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
            let bytes = seed.seal(&parts(&aad), &plaintext).encode();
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

        // Each part is a separate header, so the same bytes split at another point, or joined
        // into one part, are different associated data.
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
