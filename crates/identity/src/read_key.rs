//! [`ReadKey`]: the ed25519 key the root derives per repository name, which a repository registers
//! for read access. A unit holds the key alone, apart from the seed above it, so the key travels in its
//! own persisted form: a postcard enum whose variant is the version.

use std::fmt;

use serde::{Deserialize, Serialize};
use ssh_key::private::Ed25519Keypair;
use ssh_key::{PrivateKey, PublicKey};
use zeroize::Zeroizing;

use crate::encoding::{self, Format};
use crate::error::{Error, Result};

/// An ed25519 key derived from the root by a repository's name, for reading that repository over
/// SSH.
///
/// [`Seed::read_key`](crate::Seed::read_key) derives one. [`ReadKey::public_key`] is the key a
/// repository registers, `PrivateKey::from` authenticates an SSH session with it, and
/// [`ReadKey::to_bytes`] and `TryFrom<&[u8]>` carry it to the unit that fetches.
///
/// # Examples
///
/// ```
/// use identity::{ReadKey, Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let key = root.read_key(&"infra".parse()?);
/// let delivered = ReadKey::try_from(key.to_bytes().as_slice())?;
/// assert_eq!(delivered.public_key(), key.public_key());
/// # Ok::<(), identity::Error>(())
/// ```
///
/// Cloning a read key fails to compile:
///
/// ```compile_fail,E0599
/// let key = identity::Seed::<identity::Root>::generate().read_key(&"infra".parse().unwrap());
/// let copy = key.clone();
/// ```
///
/// as does serializing one:
///
/// ```compile_fail,E0277
/// fn serialize<T: serde::Serialize>(_: &T) {}
/// serialize(&identity::Seed::<identity::Root>::generate().read_key(&"infra".parse().unwrap()));
/// ```
pub struct ReadKey {
    bytes: Zeroizing<[u8; 32]>,
}

/// A read key as written; the variant is the version.
#[derive(Serialize, Deserialize)]
enum Persisted {
    V1(Zeroizing<[u8; 32]>),
}

impl Format for Persisted {
    const NAME: &'static str = "a read key";
    const LATEST: u32 = 1;
}

impl ReadKey {
    /// Returns the read key of the ed25519 secret key `bytes`.
    pub(crate) fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        ReadKey { bytes }
    }

    /// Returns the key's public half, which the repository registers for read access.
    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        PublicKey::from(Ed25519Keypair::from_seed(&self.bytes).public)
    }

    /// Returns the key's persisted form, in a buffer zeroized on drop.
    #[must_use]
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(encoding::encode(&Persisted::V1(self.bytes.clone())))
    }
}

impl TryFrom<&[u8]> for ReadKey {
    type Error = Error;

    /// Decodes the bytes [`ReadKey::to_bytes`] writes.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the bytes declare a version newer than this crate reads, and
    /// [`Error::Decode`] when they fail to decode or differ from the encoding of the key they
    /// decode to.
    fn try_from(bytes: &[u8]) -> Result<Self> {
        let Persisted::V1(bytes) = encoding::decode(bytes)?;
        Ok(ReadKey::new(bytes))
    }
}

/// Returns the key in SSH's form, which authenticates an SSH session as
/// [`ReadKey::public_key`].
impl From<&ReadKey> for PrivateKey {
    fn from(key: &ReadKey) -> Self {
        PrivateKey::from(Ed25519Keypair::from_seed(&key.bytes))
    }
}

impl fmt::Debug for ReadKey {
    /// Elides the key: `ReadKey { .. }`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReadKey { .. }")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    // The vectors are computed with independent BLAKE3 and Ed25519 implementations (Python's
    // `blake3` and `cryptography`), the public key encoded as RFC 4253 section 6.6 specifies.
    #[test]
    fn read_key_matches_the_known_answer() {
        let root = fixture::known_root();
        let infra = root.read_key(&"infra".parse().expect("a name"));
        assert_eq!(
            hex::encode(&*infra.to_bytes()),
            "00ac242d20db98770417386f22219b04c64c6fbceb3e3cd75503b830ed6b39908a"
        );
        assert_eq!(
            infra
                .public_key()
                .to_openssh()
                .expect("an OpenSSH public key"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAa8V6aMfx4zeHk3gt7GkIgA6P/jKJ00DBxUeHhZIwxX"
        );
        let belmont = root.read_key(&"belmont".parse().expect("a name"));
        assert_eq!(
            belmont
                .public_key()
                .to_openssh()
                .expect("an OpenSSH public key"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPfgNiayA3eezv+S/01hMRGU4JzQesUxxRN4EDe1ta+U"
        );
    }

    #[test]
    fn private_key_is_the_public_keys_pair() {
        let key = fixture::known_root().read_key(&"infra".parse().expect("a name"));
        assert_eq!(PrivateKey::from(&key).public_key(), &key.public_key());
    }

    #[test]
    fn unknown_version_is_refused_by_number() {
        let key = fixture::known_root().read_key(&"infra".parse().expect("a name"));
        let bytes = key.to_bytes();
        let newer = Zeroizing::new([&[0x01], &bytes[1..]].concat());
        let refusal = ReadKey::try_from(newer.as_slice()).expect_err("version 2");
        assert_eq!(
            refusal.to_string(),
            "expected a read key of version 1 or older, found version 2"
        );
        let short = ReadKey::try_from(&bytes[..bytes.len() - 1]).expect_err("truncated");
        assert!(matches!(short, Error::Decode { .. }), "{short}");
    }

    #[test]
    fn debug_elides_the_key() {
        let key = fixture::known_root().read_key(&"infra".parse().expect("a name"));
        assert_eq!(format!("{key:?}"), "ReadKey { .. }");
    }
}
