//! [`Seed`] and the keys it derives.

use std::fmt;
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use ed25519_dalek::SigningKey;
use iroh_base::{EndpointId, SecretKey, Signature};
use zeroize::Zeroizing;

use crate::error::{Error, Result, Words};
use crate::file;
use crate::id::{self, Id};
use crate::level::{Host, Level, Locket, Log, Parent, Root, Unit};
use crate::name::Name;
use crate::sealed::Sealed;

/// 32 secret bytes at level `L` of the hierarchy, zeroized on drop.
///
/// Every persistent key in a locket derives from one `Seed<Root>` by BLAKE3 `derive_key`. A seed
/// derives:
///
/// - the seeds of the next level, by [`Name`] ([`Seed::child`]);
/// - one ed25519 endpoint key ([`Seed::endpoint_key`]), whose public half is [`Seed::id`];
/// - one AES-256-SIV key ([`Seed::seal`], [`Seed::open`]).
///
/// Each key derives under a context of the seed's level, so equal bytes at two levels hold
/// distinct keys. Derivation is one-way: no seed is computable from its children or keys.
///
/// A seed is neither `Clone` nor `Serialize`. Its bytes leave the crate only in a
/// [`Credential`](crate::Credential), a new root seed file ([`Seed::create_new`]) or the sealed
/// log seed ([`Seed::seal_log`]). `Debug` names its level alone.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
///
/// let root = Seed::<Root>::generate();
/// let host = root.child(&"dev".parse()?).child(&"dev-3".parse()?);
/// assert_eq!(format!("{host:?}"), "Seed<Host> { .. }");
/// # Ok::<(), identity::Error>(())
/// ```
///
/// Cloning a seed fails to compile:
///
/// ```compile_fail,E0277
/// fn clone<T: Clone>(_: &T) {}
/// clone(&identity::Seed::<identity::Root>::generate());
/// ```
///
/// as does serializing one:
///
/// ```compile_fail,E0277
/// fn serialize<T: serde::Serialize>(_: &T) {}
/// serialize(&identity::Seed::<identity::Root>::generate());
/// ```
pub struct Seed<L> {
    bytes: Zeroizing<[u8; 32]>,
    path: Option<PathBuf>,
    level: PhantomData<L>,
}

impl<L: Level> Seed<L> {
    /// Returns the seed of `bytes`.
    pub(crate) fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        Seed {
            bytes,
            path: None,
            level: PhantomData,
        }
    }

    /// Returns the seed's bytes.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Returns the file [`Seed::read`] read the seed from, or `None` for a generated or derived
    /// seed.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the seed's ed25519 endpoint key.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{EndpointId, Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// assert_eq!(host.endpoint_key().public(), EndpointId::from(host.id()));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn endpoint_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(L::ENDPOINT_KEY, &[self.bytes.as_slice()]))
    }

    /// Returns the seed's id, the public half of [`Seed::endpoint_key`].
    ///
    /// # Examples
    ///
    /// A locket seed computes the id of every host it derives:
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let three = locket.child(&"dev-3".parse()?).id();
    /// let four = locket.child(&"dev-4".parse()?).id();
    /// assert_ne!(three, four);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn id(&self) -> Id<L> {
        Id::new(self.endpoint_key().public())
    }

    /// Seals `plaintext` under this seed, binding each part of `aad` as associated data.
    ///
    /// Each part is one RFC 5297 header, so `[a, b]` and `[ab]` bind different data. Sealing is
    /// deterministic: the same seed, parts and plaintext seal to the same value.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let aad: &[&[u8]] = &[b"users/dyl/.netrc.secret", b"/home/dyl/.netrc"];
    /// let sealed = root.seal(aad, b"hunter2");
    /// assert_eq!(sealed, root.seal(aad, b"hunter2"));
    /// assert_eq!(*root.open(aad, &sealed)?, b"hunter2");
    /// assert!(root.open(&[b"users/dyl/.netrc.secret"], &sealed).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `aad` has more than 126 parts, the limit of RFC 5297's S2V.
    #[must_use]
    pub fn seal(&self, aad: &[&[u8]], plaintext: &[u8]) -> Sealed {
        Sealed::seal(&self.sealing_key(), aad, plaintext)
    }

    /// Opens `sealed` with `aad`, returning the plaintext zeroized on drop.
    ///
    /// # Examples
    ///
    /// A locket seals for one host, and that host's seed opens it:
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let sealed = locket.child(&"dev-3".parse()?).seal(&[b"token"], b"hunter2");
    ///
    /// let host = locket.child(&"dev-3".parse()?);
    /// assert_eq!(*host.open(&[b"token"], &sealed)?, b"hunter2");
    /// assert!(locket.child(&"dev-4".parse()?).open(&[b"token"], &sealed).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Open`] if `sealed` fails authentication under this seed and `aad`.
    pub fn open(&self, aad: &[&[u8]], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.sealing_key(), aad)
    }

    /// Returns this seed's 64-byte AES-256-SIV key.
    fn sealing_key(&self) -> Zeroizing<[u8; 64]> {
        derive(L::SEALING_KEY, &[self.bytes.as_slice()])
    }
}

impl<L: Parent> Seed<L> {
    /// Derives the child seed named `name`.
    ///
    /// The child is BLAKE3 `derive_key` under [`Parent::CONTEXT`] of the seed's 32 bytes followed
    /// by the name. The fixed seed length makes each (seed, name) pair a distinct input; the
    /// context separates levels.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Locket, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let dev: Seed<Locket> = root.child(&"dev".parse()?);
    /// assert_eq!(dev.id(), root.child(&"dev".parse()?).id());
    /// assert_ne!(dev.id(), root.child(&"prod".parse()?).id());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn child(&self, name: &Name) -> Seed<L::Child> {
        Seed::new(derive(
            L::CONTEXT,
            &[self.bytes.as_slice(), name.as_str().as_bytes()],
        ))
    }
}

impl Seed<Locket> {
    /// Signs the endpoint id of a `locket` process for admission.
    ///
    /// The signature is ed25519 by the endpoint key over locket's admission context followed by
    /// the id's 32 bytes. [`Id::verify`](crate::Id::verify) on the locket's id checks it.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, SecretKey, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let process = SecretKey::from_bytes(&[7; 32]).public();
    /// let signature = locket.sign(&process);
    /// assert!(locket.id().verify(&process, &signature).is_ok());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn sign(&self, endpoint: &EndpointId) -> Signature {
        self.endpoint_key().sign(&id::admission(endpoint))
    }

    /// Derives the log's seed.
    ///
    /// The log's seed derives under a context of its own, so no host's name derives it. Its id
    /// names the log, whichever host serves it.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// assert_eq!(locket.log().id(), locket.log().id());
    /// assert_ne!(locket.log().id().to_string(), locket.child(&"log".parse()?).id().to_string());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn log(&self) -> Seed<Log> {
        Seed::new(derive(LOG, &[self.bytes.as_slice()]))
    }

    /// Seals the log's seed to host `host`, which opens it with [`Seed::open_log`].
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let sealed = locket.seal_log(&"dev-3".parse()?);
    /// let opened = locket.child(&"dev-3".parse()?).open_log(&sealed)?;
    /// assert_eq!(opened.id(), locket.log().id());
    /// assert!(locket.child(&"dev-4".parse()?).open_log(&sealed).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn seal_log(&self, host: &Name) -> Sealed {
        self.child(host)
            .seal(&[LOG.as_bytes()], self.log().as_bytes())
    }
}

// Every key, id and sealed value derives from these bytes.

/// The BLAKE3 `derive_key` context of the log's seed, and the associated data its sealed copy is
/// bound to.
const LOG: &str = "locket 2026-12-04 log seed";

/// The BLAKE3 `derive_key` context of a unit's seed, which its host derives by the unit's name.
const UNIT: &str = "locket 2026-12-04 unit seed";

/// The BLAKE3 `derive_key` context of a secret a host derives by name.
const DERIVED_SECRET: &str = "locket 2026-12-03 derived secret";

/// The BLAKE3 `derive_key` context of an Ed25519 signing key a host derives by name.
const ED25519_KEY: &str = "locket 2026-12-03 ed25519 key";

/// The BLAKE3 `derive_key` context of a P-256 ECDSA signing key a host derives by name.
const P256_KEY: &str = "locket 2026-12-04 p256 key";

/// The BLAKE3 `derive_key` context of a host's SSH host key.
const SSH_HOST_KEY: &str = "locket 2026-12-04 ssh host key";

/// The BLAKE3 `derive_key` context of the SSH user key a host authorizes.
const SSH_USER_KEY: &str = "locket 2026-12-04 ssh user key";
impl Seed<Host> {
    /// Derives the seed of the unit named `name`, a systemd service of this host.
    ///
    /// The unit's seed is BLAKE3 `derive_key` under its own context of the host seed's 32 bytes
    /// followed by the name, so `deploy` computes a unit's id from the root seed as it computes
    /// the host's, and the unit, holding its own seed alone, derives nothing of its host's.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed, Unit};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let runner: Seed<Unit> = host.unit(&"runner".parse()?);
    /// assert_eq!(runner.id(), host.unit(&"runner".parse()?).id());
    /// assert_ne!(runner.id(), host.unit(&"gateway".parse()?).id());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn unit(&self, name: &Name) -> Seed<Unit> {
        Seed::new(self.derived(UNIT, name.as_str()))
    }

    /// Returns the ed25519 host key the host's sshd presents.
    ///
    /// Whoever derives the host's seed derives the key, and so recognises the host.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// assert_ne!(host.ssh_host_key().public(), host.endpoint_key().public());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn ssh_host_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(SSH_HOST_KEY, &[self.bytes.as_slice()]))
    }

    /// Returns the ed25519 user key the host's sshd authorizes for root and each user it carries.
    ///
    /// The host derives it from its own seed, a client from the root seed.
    #[must_use]
    pub fn ssh_user_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(SSH_USER_KEY, &[self.bytes.as_slice()]))
    }

    /// Returns the secret the host derives by `name`: 32 bytes of BLAKE3 `derive_key` under its
    /// own context of the seed's bytes followed by the name, as lowercase hex.
    ///
    /// The host derives it from its own seed, `deploy` from the root seed, so one key, host and
    /// name give one value, whatever machine the host runs on.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let host = root.child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let password = host.derived_secret("admin-password");
    /// assert_eq!(password.len(), 64);
    /// assert_eq!(password, root.child(&"dev".parse()?).child(&"dev-3".parse()?).derived_secret("admin-password"));
    /// assert_ne!(password, host.derived_secret("api-key"));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn derived_secret(&self, name: &str) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.derived(DERIVED_SECRET, name).as_slice()))
    }

    /// Returns the Ed25519 signing key the host derives by `name`: its 32-byte secret key is
    /// BLAKE3 `derive_key` under its own context of the seed's bytes followed by the name.
    ///
    /// The host derives it from its own seed, `deploy`, which publishes its public key, from the
    /// root seed.
    #[must_use]
    pub fn ed25519_key(&self, name: &str) -> SigningKey {
        SigningKey::from_bytes(&self.derived(ED25519_KEY, name))
    }

    /// Returns the P-256 ECDSA signing key the host derives by `name`: its secret scalar is the
    /// first of BLAKE3 `derive_key` under its own context of the seed's bytes followed by the name
    /// and a round byte, from 0, that is a scalar of the curve, nonzero and below its order.
    ///
    /// The host derives it from its own seed, `deploy`, which publishes its public key, from the
    /// root seed.
    #[must_use]
    pub fn p256_key(&self, name: &str) -> p256::ecdsa::SigningKey {
        (0..=u8::MAX)
            .find_map(|round| {
                let bytes: Zeroizing<[u8; 32]> = derive(
                    P256_KEY,
                    &[self.bytes.as_slice(), name.as_bytes(), &[round]],
                );
                p256::ecdsa::SigningKey::from_slice(bytes.as_slice()).ok()
            })
            .expect("one of 256 derivations is a scalar of the curve")
    }

    /// Returns the 32 bytes the host derives by `name` under `context`, one context per kind of
    /// value it derives by name.
    fn derived(&self, context: &'static str, name: &str) -> Zeroizing<[u8; 32]> {
        derive(context, &[self.bytes.as_slice(), name.as_bytes()])
    }

    /// Opens the log's seed sealed to this host by [`Seed::seal_log`].
    ///
    /// # Errors
    ///
    /// [`Error::Open`] if `sealed` is not the log's seed sealed to this host.
    pub fn open_log(&self, sealed: &Sealed) -> Result<Seed<Log>> {
        let opened = self.open(&[LOG.as_bytes()], sealed)?;
        let mut bytes = Zeroizing::new([0; 32]);
        if opened.len() != bytes.len() {
            return Err(Error::Open);
        }
        bytes.copy_from_slice(&opened);
        Ok(Seed::new(bytes))
    }
}

impl Seed<Root> {
    /// Generates a root seed from the operating system's random source.
    ///
    /// The seed exists only in the returned value; [`Seed::create_new`] also writes it to a file.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let one = Seed::<Root>::generate();
    /// let two = Seed::<Root>::generate();
    /// assert_ne!(one.id(), two.id());
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the operating system's random source fails.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::fill(bytes.as_mut_slice())
            .expect("the operating system's random source fills 32 bytes");
        Seed::new(bytes)
    }

    /// Generates a root seed and writes it to a new file at `path`: 64 hex characters and a
    /// newline, mode 0600.
    ///
    /// As with [`File::create_new`](std::fs::File::create_new), an existing file at `path` is
    /// refused and left unchanged. The file and its directory entry are synced before returning.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let dir = tempfile::tempdir()?;
    /// let path = dir.path().join("root.seed");
    ///
    /// let root = Seed::<Root>::create_new(&path)?;
    /// assert_eq!(Seed::<Root>::read(&path)?.id(), root.id());
    /// assert!(Seed::<Root>::create_new(&path).is_err());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be written, of kind
    /// [`AlreadyExists`](std::io::ErrorKind::AlreadyExists) if a file exists at `path`.
    ///
    /// # Panics
    ///
    /// Panics when the operating system's random source fails.
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        let seed = Self::generate();
        seed.write_new(path)?;
        Ok(seed)
    }

    /// Writes the seed to a new file at `path`, as [`Seed::create_new`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let dir = tempfile::tempdir()?;
    /// let path = dir.path().join("root.seed");
    ///
    /// let root = Seed::<Root>::generate();
    /// root.write_new(&path)?;
    /// assert_eq!(Seed::<Root>::read(&path)?.id(), root.id());
    /// assert!(root.write_new(&path).is_err());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be written, of kind
    /// [`AlreadyExists`](std::io::ErrorKind::AlreadyExists) if a file exists at `path`.
    pub fn write_new(&self, path: impl AsRef<Path>) -> Result<()> {
        let mut text = Zeroizing::new([b'\n'; 65]);
        hex::encode_to_slice(self.as_bytes(), &mut text[..64])
            .expect("32 bytes encode to 64 hex characters");
        file::create_new(path, 0o600, |file| file.write_all(text.as_slice()))?;
        Ok(())
    }

    /// Returns the seed as 24 BIP-39 English words, separated by spaces: its 32 bytes as the
    /// mnemonic's entropy, followed by the checksum.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let words = root.words();
    /// assert_eq!(words.split(' ').count(), 24);
    /// assert_eq!(Seed::<Root>::from_words(&words)?.id(), root.id());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn words(&self) -> Zeroizing<String> {
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::from_entropy(self.as_bytes())
                .expect("32 bytes are a BIP-39 entropy of 24 words"),
        );
        let mut words = Zeroizing::new(String::new());
        for (index, word) in mnemonic.words().enumerate() {
            if index > 0 {
                words.push(' ');
            }
            words.push_str(word);
        }
        words
    }

    /// Returns the seed of the 24 BIP-39 English `words` [`Seed::words`] writes, separated by
    /// ASCII whitespace.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed, Words};
    ///
    /// let zero = ["abandon"; 23].join(" ") + " art";
    /// let root = Seed::<Root>::from_words(&zero)?;
    /// assert_eq!(root.words().as_str(), zero);
    /// assert!(matches!(
    ///     Seed::<Root>::from_words("abandon abandon"),
    ///     Err(identity::Error::Words(Words::Count { found: 2 }))
    /// ));
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Words`]: [`Words::Count`] for a number of words other than 24, whether or not
    /// they are a shorter BIP-39 phrase, [`Words::Unknown`] for a word the list lacks and
    /// [`Words::Checksum`] for words whose checksum fails.
    pub fn from_words(words: &str) -> Result<Self> {
        let found = words.split_ascii_whitespace().count();
        if found != 24 {
            return Err(Words::Count { found }.into());
        }
        let normalized =
            Zeroizing::new(words.split_ascii_whitespace().collect::<Vec<_>>().join(" "));
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &normalized).map_err(
                |error| match error {
                    bip39::Error::UnknownWord(index) => Words::Unknown {
                        position: index + 1,
                    },
                    bip39::Error::InvalidChecksum => Words::Checksum,
                    bip39::Error::BadWordCount(_)
                    | bip39::Error::BadEntropyBitCount(_)
                    | bip39::Error::AmbiguousLanguages(_) => {
                        unreachable!("24 words of one language make 32 bytes of entropy")
                    }
                },
            )?,
        );
        let (entropy, length) = mnemonic.to_entropy_array();
        let entropy = Zeroizing::new(entropy);
        let mut bytes = Zeroizing::new([0; 32]);
        bytes.copy_from_slice(&entropy[..length]);
        Ok(Seed::new(bytes))
    }

    /// Reads the root seed in the file at `path`: 64 hex characters, surrounding ASCII whitespace
    /// ignored.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let dir = tempfile::tempdir()?;
    /// let path = dir.path().join("root.seed");
    /// std::fs::write(&path, format!("{}\n", "07".repeat(32)))?;
    ///
    /// let root = Seed::<Root>::read(&path)?;
    /// assert_eq!(root.id(), Seed::<Root>::read(&path)?.id());
    /// assert_eq!(root.path(), Some(path.as_path()));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, and [`Error::Seed`] if it does not hold a seed.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let contents = Zeroizing::new(fs_err::read(path)?);
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(contents.trim_ascii(), bytes.as_mut_slice()).map_err(|_| {
            Error::Seed {
                path: path.to_owned(),
            }
        })?;
        Ok(Seed {
            path: Some(path.to_owned()),
            ..Seed::new(bytes)
        })
    }
}

impl<L: Level> fmt::Debug for Seed<L> {
    /// Writes the level and elides the bytes: `Seed<Host> { .. }`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Seed<{}> {{ .. }}", L::NAME)
    }
}

/// Returns `N` bytes of BLAKE3 `derive_key` output under `context` for the concatenation of
/// `material`.
///
/// The hasher and the output reader, which hold copies of `material`, are zeroized on drop.
fn derive<const N: usize>(context: &'static str, material: &[&[u8]]) -> Zeroizing<[u8; N]> {
    let mut hasher = Zeroizing::new(blake3::Hasher::new_derive_key(context));
    for part in material {
        hasher.update(part);
    }
    let mut output = Zeroizing::new([0; N]);
    Zeroizing::new(hasher.finalize_xof()).fill(output.as_mut_slice());
    output
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::io;
    use std::os::unix::fs::PermissionsExt as _;

    use iroh_base::PublicKey;
    use proptest::prelude::*;

    use super::*;
    use crate::fixture::{self, ROOT};
    use crate::level::Locket;

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
    }

    // Computed with Python's `blake3` and `cryptography`; pins the locket's, host's, unit's and
    // log's seed contexts and their endpoint key contexts.
    #[test]
    fn derivation_matches_the_known_answer() {
        let locket = fixture::known_root().child(&name("dev"));
        let host = locket.child(&name("dev-3"));
        assert_eq!(
            locket.id().to_string(),
            "aad8bdad1a8c1dc813bc95e5484d1922365c380e137b6f8ea2d35820fd140d9d"
        );
        assert_eq!(
            host.id().to_string(),
            "6f0d4018220de03bbe8c000c77140421d03098d1b7aab9039b92fccbbf136ac1"
        );
        assert_eq!(
            host.unit(&name("runner")).id().to_string(),
            "d1d6f88725faddd36bfb746c44a553c6b3efe0de78add93003cde3c0171b365e"
        );
        assert_eq!(
            locket.log().id().to_string(),
            "63de27f615711f75eadd7a9603116e90dbfad39112f08f03da89e320d5bf9999"
        );
    }

    // Computed with b3sum's `--derive-key`: the host `dev-3` of `dev` under the known root.
    #[test]
    fn derived_secret_matches_the_known_answer() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        assert_eq!(
            *host.derived_secret("admin-password"),
            "f32b1a705d59a370a3b9a23971248d8d03d4223ae6927af4b8f4735f1d40fe0f"
        );
    }

    // Computed with Python's `blake3` and `cryptography`: the key `dkim` of the host `dev-3` of
    // `dev` under the known root, and its public key.
    #[test]
    fn ed25519_key_matches_the_known_answer() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let key = host.ed25519_key("dkim");
        assert_eq!(
            hex::encode(key.to_bytes()),
            "2245113071d0dc5d5e0019e958e72965f89110f73475b34f41ec4b417d03c6e6"
        );
        assert_eq!(
            hex::encode(key.verifying_key().to_bytes()),
            "38c04906ae8ba6493f6592cec0f7c748362a41beeaa1e10907327721cc49b777"
        );
        assert_ne!(key.to_bytes(), host.ed25519_key("other").to_bytes());
    }

    // A P-256 key derives alike from one seed and name, and apart by name and from the Ed25519
    // key of the name.
    #[test]
    fn p256_key_derives_by_name() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let key = host.p256_key("backup");
        assert_eq!(key.to_bytes(), host.p256_key("backup").to_bytes());
        assert_ne!(key.to_bytes(), host.p256_key("other").to_bytes());
        assert_ne!(
            key.to_bytes().as_slice(),
            host.ed25519_key("backup").to_bytes().as_slice()
        );
    }

    #[test]
    fn read_refuses_contents_other_than_a_seed() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("root.seed");
        let short = "07".repeat(31);
        let long = format!("{ROOT}07");
        let not_hex = "zz".repeat(32);
        let raw = [0xff; 32];
        let contents: [&[u8]; 5] = [
            b"",
            short.as_bytes(),
            long.as_bytes(),
            not_hex.as_bytes(),
            &raw,
        ];
        for contents in contents {
            std::fs::write(&path, contents).expect("writing the seed file");
            let refusal = Seed::<Root>::read(&path).expect_err("contents other than a seed");
            assert!(matches!(refusal, Error::Seed { .. }), "{refusal}");
        }
        let refusal = Seed::<Root>::read(dir.path().join("absent")).expect_err("no file");
        assert!(matches!(refusal, Error::Io(_)), "{refusal}");
    }

    #[test]
    fn create_new_writes_a_private_seed_file_once() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("root.seed");
        let created = Seed::<Root>::create_new(&path).expect("a new root seed file");

        let mode = std::fs::metadata(&path)
            .expect("the seed file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let contents = std::fs::read(&path).expect("the seed file");
        assert_eq!((contents.len(), contents.last()), (65, Some(&b'\n')));
        assert_eq!(
            Seed::<Root>::read(&path).expect("the seed").id(),
            created.id()
        );

        let refusal = Seed::<Root>::create_new(&path).expect_err("an existing file");
        assert!(
            matches!(&refusal, Error::Io(error) if error.kind() == io::ErrorKind::AlreadyExists),
            "{refusal}"
        );
        assert_eq!(
            Seed::<Root>::read(&path).expect("the seed").id(),
            created.id()
        );
    }

    // A host's seed bytes read as a root seed hold the root's keys: they open nothing sealed to
    // the host, and bind another endpoint.
    #[test]
    fn host_seed_read_as_a_root_opens_nothing_of_the_hosts() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let aad: &[&[u8]] = &[b"users/dyl/.netrc.secret", b"/home/dyl/.netrc"];
        let sealed = host.seal(aad, b"hunter2");

        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("root.seed");
        std::fs::write(&path, hex::encode(host.as_bytes())).expect("writing the seed file");
        let as_root = Seed::<Root>::read(&path).expect("32 bytes in hex");
        assert!(matches!(as_root.open(aad, &sealed), Err(Error::Open)));
        assert_ne!(
            as_root.endpoint_key().public(),
            host.endpoint_key().public()
        );
    }

    #[test]
    fn debug_names_the_level_alone() {
        let root = fixture::known_root();
        assert_eq!(format!("{root:?}"), "Seed<Root> { .. }");
        let host = root.child(&name("dev")).child(&name("dev-3"));
        assert_eq!(format!("{host:?}"), "Seed<Host> { .. }");
    }

    proptest! {
        // Siblings, cousins, one name at two depths, and the root each have their own endpoint.
        #[test]
        fn derivation_separates_paths(
            root in any::<[u8; 32]>(),
            a in fixture::name(),
            b in fixture::name(),
        ) {
            prop_assume!(a != b);
            let root = fixture::seed::<Root>(root);
            let (locket_a, locket_b) = (root.child(&a), root.child(&b));
            let ids: [PublicKey; 6] = [
                root.endpoint_key().public(),
                locket_a.endpoint_key().public(),
                locket_b.endpoint_key().public(),
                locket_a.child(&a).endpoint_key().public(),
                locket_a.child(&b).endpoint_key().public(),
                locket_b.child(&a).endpoint_key().public(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }

        // A seed's endpoint key, the two halves of its sealing key and each child differ: the
        // context alone separates the endpoint and sealing keys, whose input is the seed itself.
        #[test]
        fn derivation_separates_keys_and_children(seed in any::<[u8; 32]>(), name in fixture::name()) {
            let seed = fixture::seed::<Root>(seed);
            let endpoint_key = seed.endpoint_key().to_bytes();
            let sealing_key = seed.sealing_key();
            let (sealing_low, sealing_high) = sealing_key.split_at(32);
            let child = seed.child(&name);
            let keys: [&[u8]; 4] =
                [endpoint_key.as_slice(), sealing_low, sealing_high, child.as_bytes()];
            prop_assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
        }

        // A host's endpoint key, SSH host key and SSH user key differ: each derives under a
        // context of its own.
        #[test]
        fn derivation_separates_a_hosts_ssh_keys(seed in any::<[u8; 32]>()) {
            let host = fixture::seed::<Host>(seed);
            let keys: [PublicKey; 3] = [
                host.endpoint_key().public(),
                host.ssh_host_key().public(),
                host.ssh_user_key().public(),
            ];
            prop_assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
        }

        // A host's units each have their own endpoint, apart from the host's: the unit's seed
        // derives under a context of its own.
        #[test]
        fn derivation_separates_a_hosts_units(
            seed in any::<[u8; 32]>(),
            a in fixture::name(),
            b in fixture::name(),
        ) {
            prop_assume!(a != b);
            let host = fixture::seed::<Host>(seed);
            let ids: [PublicKey; 3] = [
                host.endpoint_key().public(),
                host.unit(&a).endpoint_key().public(),
                host.unit(&b).endpoint_key().public(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }

        // A locket's signature over one endpoint verifies under its own id alone, and over that
        // endpoint alone.
        #[test]
        fn signature_verifies_for_its_locket_and_endpoint(
            locket in any::<[u8; 32]>(),
            other in any::<[u8; 32]>(),
            endpoint in any::<[u8; 32]>(),
            elsewhere in any::<[u8; 32]>(),
        ) {
            prop_assume!(locket != other && endpoint != elsewhere);
            let (locket, other) = (fixture::seed::<Locket>(locket), fixture::seed::<Locket>(other));
            let endpoint = SecretKey::from_bytes(&endpoint).public();
            let elsewhere = SecretKey::from_bytes(&elsewhere).public();
            let signature = locket.sign(&endpoint);
            prop_assert!(locket.id().verify(&endpoint, &signature).is_ok());
            prop_assert!(matches!(locket.id().verify(&elsewhere, &signature), Err(Error::Signature)));
            prop_assert!(matches!(other.id().verify(&endpoint, &signature), Err(Error::Signature)));
            let unprefixed = locket.endpoint_key().sign(endpoint.as_bytes());
            prop_assert!(matches!(locket.id().verify(&endpoint, &unprefixed), Err(Error::Signature)));
        }

        // One parent's bytes and one name derive a distinct child at each level: the level's
        // context is the only input that differs.
        #[test]
        fn derivation_separates_levels(parent in any::<[u8; 32]>(), name in fixture::name()) {
            let ids: [PublicKey; 2] = [
                fixture::seed::<Root>(parent).child(&name).endpoint_key().public(),
                fixture::seed::<Locket>(parent).child(&name).endpoint_key().public(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }
    }

    /// Returns the root seed of `bytes`.
    fn root_of(bytes: [u8; 32]) -> Seed<Root> {
        Seed::new(Zeroizing::new(bytes))
    }

    // The words of 32 bytes are the BIP-39 English mnemonic of that entropy, the checksum word
    // last: the published vectors for 256 bits read both ways.
    #[test]
    fn words_are_the_published_bip39_vectors() {
        let repeated = |word: &str, last: &str| format!("{} {last}", [word; 23].join(" "));
        let vectors = [
            ([0x00; 32], repeated("abandon", "art")),
            (
                [0x7f; 32],
                "legal winner thank year wave sausage worth useful legal winner thank year wave \
                 sausage worth useful legal winner thank year wave sausage worth title"
                    .to_owned(),
            ),
            (
                [0x80; 32],
                "letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd \
                 amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic \
                 bless"
                    .to_owned(),
            ),
            ([0xff; 32], repeated("zoo", "vote")),
        ];
        for (bytes, words) in vectors {
            assert_eq!(root_of(bytes).words().as_str(), words);
            let read = Seed::<Root>::from_words(&words).expect("the vector's words");
            assert_eq!(read.as_bytes(), &bytes);
        }
    }

    // Words are separated by any ASCII whitespace, and a key typed with line breaks reads as
    // the key.
    #[test]
    fn words_read_across_whitespace() {
        let root = root_of([0x42; 32]);
        let broken = root.words().replace(' ', "\n  ");
        let read = Seed::<Root>::from_words(&format!("\t{broken}\n")).expect("the words");
        assert_eq!(read.as_bytes(), root.as_bytes());
    }

    // A phrase that is not 24 words, a word off the list and a checksum that fails are each the
    // refusal of their own kind; a shorter phrase that is valid BIP-39 is still no key.
    #[test]
    fn words_refuse_what_is_not_a_key() {
        let valid = root_of([0x42; 32]).words();
        let words: Vec<&str> = valid.split(' ').collect();
        let refused = |text: &str| match Seed::<Root>::from_words(text) {
            Err(Error::Words(refusal)) => refusal,
            other => panic!("expected a refusal of the words, found {other:?}"),
        };
        assert_eq!(refused(""), Words::Count { found: 0 });
        assert_eq!(refused(&words[..23].join(" ")), Words::Count { found: 23 });
        assert_eq!(
            refused(&format!("{} abandon", valid.as_str())),
            Words::Count { found: 25 }
        );
        let twelve = format!("{} about", ["abandon"; 11].join(" "));
        assert_eq!(refused(&twelve), Words::Count { found: 12 });

        let mut mistyped = words.clone();
        mistyped[6] = "locket";
        assert_eq!(refused(&mistyped.join(" ")), Words::Unknown { position: 7 });

        let swapped = format!("{} abandon", words[..23].join(" "));
        assert_eq!(refused(&swapped), Words::Checksum);
    }

    // A secret sealed under a key opens under the key read from its words, and one sealed under
    // another key does not.
    #[test]
    fn a_secret_opens_under_the_key_read_from_its_words() {
        let root = Seed::<Root>::generate();
        let sealed = root.seal(&[b"secrets/token"], b"hunter2");
        let restored = Seed::<Root>::from_words(&root.words()).expect("the words");
        let opened = restored
            .open(&[b"secrets/token"], &sealed)
            .expect("the secret");
        assert_eq!(opened.as_slice(), b"hunter2");
        let other = Seed::<Root>::generate();
        assert!(other.open(&[b"secrets/token"], &sealed).is_err());
    }

    proptest! {
        // Any 32 bytes are 24 words and read back as the bytes.
        #[test]
        fn words_round_trip(bytes in any::<[u8; 32]>()) {
            let root = root_of(bytes);
            let read = Seed::<Root>::from_words(&root.words()).expect("the words");
            prop_assert_eq!(read.as_bytes(), &bytes);
        }
    }
}
