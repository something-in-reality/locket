//! [`Seed`] and the keys it derives.

use std::fmt;
#[cfg(unix)]
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use iroh_base::{SecretKey, Signature};
use zeroize::Zeroizing;

use crate::error::{Error, Mnemonic, Result};
use crate::id::Id;
use crate::level::{Component, Host, Level, Locket, Parent, Root};
use crate::name::Name;
use crate::sealed::Sealed;

/// 32 secret bytes at level `L` of the hierarchy, zeroized on drop.
///
/// Every persistent key in a locket derives from one `Seed<Root>` by BLAKE3 `derive_key`. A seed
/// derives:
///
/// - the seeds of the next level, by [`Name`] ([`Seed::child`]);
/// - one ed25519 endpoint key ([`Seed::endpoint_key`]), whose public half is [`Seed::id`];
/// - one P-256 key of its principal's tokens ([`Seed::p256_key`]), and one P-256 key by each
///   name ([`Seed::named_p256_key`]);
/// - one AES-256-SIV key ([`Seed::seal`], [`Seed::open`]).
///
/// Each key derives under a context of the seed's level, so equal bytes at two levels hold
/// distinct keys. Derivation is one-way: no seed is computable from its children or keys.
///
/// A seed is neither `Clone` nor `Serialize`. Its bytes leave the crate only in a
/// [`Credential`](crate::Credential), a new root seed file ([`Seed::create_new`]), the root's words
/// ([`Seed::words`]). `Debug` names its level alone.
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

    /// Returns the seed whose 32 bytes `text` writes as 64 hex characters, around which
    /// whitespace is ignored.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::from_hex(&"07".repeat(32))?;
    /// assert_eq!(root.id(), Seed::<Root>::from_hex(&"07".repeat(32))?.id());
    /// assert!(Seed::<Root>::from_hex("07").is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Hex`] if `text` is not 64 hex characters.
    pub fn from_hex(text: &str) -> Result<Self> {
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(text.trim_ascii(), bytes.as_mut_slice()).map_err(|_| Error::Hex)?;
        Ok(Seed::new(bytes))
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

    /// Returns the seed's P-256 key: the key its principal's OIDC tokens are signed with, whose
    /// public half an identity provider is given.
    ///
    /// Its secret scalar is the first derivation under its own context, of the seed's level's
    /// context, the seed and a round byte from 0, that is a scalar of the curve, nonzero and below
    /// its order. No [`Seed::named_p256_key`] is this key.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let secrets = host.component(&"secrets".parse()?);
    /// assert_ne!(secrets.p256_key().verifying_key(), host.p256_key().verifying_key());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn p256_key(&self) -> p256::ecdsa::SigningKey {
        self.p256(P256_KEY, &[])
    }

    /// Returns the seed's P-256 key named `name`: the key its principal signs with by that name,
    /// an ACME account's or a certificate's.
    ///
    /// Its secret scalar is the first derivation under a context of its own, apart from
    /// [`Seed::p256_key`]'s, of the seed's level's context, the seed, the length of `name` as 8
    /// bytes little-endian, `name`, and a round byte from 0, that is a scalar of the curve, nonzero
    /// and below its order. No name derives the key of the principal's tokens.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let proxy = host.component(&"reverse-proxy".parse()?);
    /// let public = |key: p256::ecdsa::SigningKey| *key.verifying_key();
    /// let one = public(proxy.named_p256_key("example.org"));
    /// assert_eq!(one, public(proxy.named_p256_key("example.org")));
    /// assert_ne!(one, public(proxy.named_p256_key("mail.example.org")));
    /// assert_ne!(one, public(proxy.p256_key()));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn named_p256_key(&self, name: &str) -> p256::ecdsa::SigningKey {
        let length = (name.len() as u64).to_le_bytes();
        self.p256(NAMED_P256_KEY, &[&length, name.as_bytes()])
    }

    /// Returns the P-256 key whose secret scalar is the first derivation under `context`, of the
    /// level's context, the seed, `material` and a round byte from 0, that is a scalar of the
    /// curve.
    fn p256(&self, context: &'static str, material: &[&[u8]]) -> p256::ecdsa::SigningKey {
        (0..=u8::MAX)
            .find_map(|round| {
                let round = [round];
                let parts: Vec<&[u8]> = [L::ENDPOINT_KEY.as_bytes(), self.bytes.as_slice()]
                    .into_iter()
                    .chain(material.iter().copied())
                    .chain([round.as_slice()])
                    .collect();
                let derived: Zeroizing<[u8; 32]> = derive(context, &parts);
                p256::ecdsa::SigningKey::from_slice(derived.as_slice()).ok()
            })
            .expect("one of 256 derivations is a scalar of the curve")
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

// Every key, id and sealed value derives from these bytes.

/// The BLAKE3 `derive_key` context of a component's seed, which its host derives by the
/// component's name.
const COMPONENT: &str = "locket 2026-12-04 unit seed";

/// The context of a seed's P-256 key, which signs its principal's tokens, beside its level's.
const P256_KEY: &str = "locket 2026-12-11 p256 key";

/// The context of a seed's named P-256 keys, beside its level's.
const NAMED_P256_KEY: &str = "locket 2026-12-12 named p256 key";

impl Seed<Locket> {
    /// Returns the locket's signature of `message`: ed25519 by its endpoint key, which its id
    /// verifies ([`Id::verify`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let signature = locket.sign(b"serial 1");
    /// assert!(locket.id().verify(b"serial 1", &signature).is_ok());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.endpoint_key().sign(message)
    }
}

impl Seed<Host> {
    /// Derives the seed of the component named `name`, which this host runs.
    ///
    /// The component's seed is BLAKE3 `derive_key` under its own context of the host seed's 32
    /// bytes followed by the name, so the command computes a component's id from the root seed as
    /// it computes the host's, and the component, holding its own seed alone, derives nothing of
    /// its host's.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed, Component};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let runner: Seed<Component> = host.component(&"runner".parse()?);
    /// assert_eq!(runner.id(), host.component(&"runner".parse()?).id());
    /// assert_ne!(runner.id(), host.component(&"gateway".parse()?).id());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn component(&self, name: &Name) -> Seed<Component> {
        Seed::new(self.derived(COMPONENT, name.as_str()))
    }

    /// Returns the 32 bytes the host derives by `name` under `context`, one context per kind of
    /// value it derives by name.
    fn derived(&self, context: &'static str, name: &str) -> Zeroizing<[u8; 32]> {
        derive(context, &[self.bytes.as_slice(), name.as_bytes()])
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
    #[cfg(unix)]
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
    #[cfg(unix)]
    pub fn write_new(&self, path: impl AsRef<Path>) -> Result<()> {
        use fs_err::os::unix::fs::OpenOptionsExt as _;

        let path = path.as_ref();
        let mut text = Zeroizing::new([b'\n'; 65]);
        hex::encode_to_slice(self.as_bytes(), &mut text[..64])
            .expect("32 bytes encode to 64 hex characters");
        if let Some(directory) = path.parent() {
            fs_err::create_dir_all(directory)?;
        }
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_slice())?;
        file.sync_all()?;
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
    /// use identity::{Mnemonic, Root, Seed};
    ///
    /// let zero = ["abandon"; 23].join(" ") + " art";
    /// let root = Seed::<Root>::from_words(&zero)?;
    /// assert_eq!(root.words().as_str(), zero);
    /// assert!(matches!(
    ///     Seed::<Root>::from_words("abandon abandon"),
    ///     Err(identity::Error::Mnemonic(Mnemonic::Count { found: 2 }))
    /// ));
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Mnemonic`]: [`Mnemonic::Count`] for a number of words other than 24, whether or not
    /// they are a shorter BIP-39 phrase, [`Mnemonic::Unknown`] for a word the list lacks and
    /// [`Mnemonic::Checksum`] for words whose checksum fails.
    pub fn from_words(words: &str) -> Result<Self> {
        let found = words.split_ascii_whitespace().count();
        if found != 24 {
            return Err(Mnemonic::Count { found }.into());
        }
        let normalized =
            Zeroizing::new(words.split_ascii_whitespace().collect::<Vec<_>>().join(" "));
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &normalized).map_err(
                |error| match error {
                    bip39::Error::UnknownWord(index) => Mnemonic::Unknown {
                        position: index + 1,
                    },
                    bip39::Error::InvalidChecksum => Mnemonic::Checksum,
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
        let invalid = || Error::Seed {
            path: path.to_owned(),
        };
        let text = std::str::from_utf8(&contents).map_err(|_| invalid())?;
        let seed = Seed::from_hex(text).map_err(|_| invalid())?;
        Ok(Seed {
            path: Some(path.to_owned()),
            ..seed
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
    use std::assert_matches;
    use std::collections::BTreeSet;

    use iroh_base::PublicKey;
    use proptest::prelude::*;

    use super::*;
    use crate::fixture;

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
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

        // A host's components each have their own endpoint, apart from the host's: the
        // component's seed derives under a context of its own.
        #[test]
        fn derivation_separates_a_hosts_components(
            seed in any::<[u8; 32]>(),
            a in fixture::name(),
            b in fixture::name(),
        ) {
            prop_assume!(a != b);
            let host = fixture::seed::<Host>(seed);
            let ids: [PublicKey; 3] = [
                host.endpoint_key().public(),
                host.component(&a).endpoint_key().public(),
                host.component(&b).endpoint_key().public(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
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

    proptest! {
        // Any 32 bytes are 24 words and read back as the bytes.
        #[test]
        fn words_round_trip(bytes in any::<[u8; 32]>()) {
            let root = fixture::seed::<Root>(bytes);
            let read = Seed::<Root>::from_words(&root.words()).expect("the words");
            prop_assert_eq!(read.as_bytes(), &bytes);
        }
    }

    // The ids are computed by Python's `blake3` and `cryptography` from the known-answer root: they
    // pin each level's seed context and endpoint key context, so no edit re-keys a host.
    #[test]
    fn each_level_derives_its_known_id() {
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
            host.component(&name("runner")).id().to_string(),
            "d1d6f88725faddd36bfb746c44a553c6b3efe0de78add93003cde3c0171b365e"
        );
    }

    /// Returns the public half of `key` as its JWK's `x` and `y`.
    fn coordinates(key: &p256::ecdsa::SigningKey) -> (String, String) {
        let jwk: serde_json::Value = serde_json::from_str(&crate::jwk(key)).expect("a JWK");
        let coordinate = |name: &str| jwk[name].as_str().expect("a coordinate").to_owned();
        (coordinate("x"), coordinate("y"))
    }

    // The coordinates are computed by Python's `blake3` and `cryptography` from the known-answer
    // root: they pin the named key's context and encoding of its name, so no edit re-keys a
    // certificate or an account.
    #[test]
    fn a_named_key_derives_its_known_public_half() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let proxy = host.component(&name("reverse-proxy"));
        let named = (
            "qxgunVgCEP2t5NuaG_9cr-8dYTH6_EQnmqM9uc15IBo".to_owned(),
            "hzryR0oi3K1ScoRwQym8fBn_tbECyid3q7jHX-q61Ic".to_owned(),
        );
        assert_eq!(coordinates(&proxy.named_p256_key("example.org")), named);
        let token = (
            "4RfpYRXQ-_wy7L7v1hrA9Gn8EwUopVADKmbmiGSm6hE".to_owned(),
            "SPWkOMsbS2V6AYKB-IyacXw_r-RLurRzf8T47-C6BxY".to_owned(),
        );
        assert_eq!(coordinates(&proxy.p256_key()), token);
    }

    #[test]
    fn two_names_give_two_keys() {
        let proxy = fixture::seed::<Component>([7; 32]);
        let keys = ["example.org", "mail.example.org", "account", ""]
            .map(|name| *proxy.named_p256_key(name).verifying_key());
        assert_eq!(
            BTreeSet::from(keys.map(|key| key.to_sec1_bytes())).len(),
            keys.len()
        );
    }

    #[test]
    fn one_name_on_two_hosts_gives_two_keys() {
        let locket = fixture::known_root().child(&name("dev"));
        let key = |host: &str| {
            let proxy = locket.child(&name(host)).component(&name("reverse-proxy"));
            *proxy.named_p256_key("example.org").verifying_key()
        };
        assert_ne!(key("dev-3"), key("dev-4"));
    }

    proptest! {
        // A named key derives under a context of its own, so no name gives the key the
        // principal's tokens are signed with.
        #[test]
        fn no_name_gives_the_token_key(seed in any::<[u8; 32]>(), name in ".{0,64}") {
            let component = fixture::seed::<Component>(seed);
            let named = *component.named_p256_key(&name).verifying_key();
            prop_assert_ne!(named, *component.p256_key().verifying_key());
        }
    }

    #[test]
    fn every_key_derives_from_the_root_by_name() {
        let id = |locket: &str, host: &str| {
            let locket = fixture::known_root().child(&name(locket));
            locket.child(&name(host)).component(&name("runner")).id()
        };
        assert_eq!(id("dev", "dev-3"), id("dev", "dev-3"));
        assert_ne!(id("dev", "dev-3"), id("dev", "dev-4"));
        assert_ne!(id("dev", "dev-3"), id("prod", "dev-3"));
    }

    #[test]
    fn a_seed_of_another_level_derives_another_key() {
        let ids = [
            *fixture::seed::<Root>([7; 32]).id().as_bytes(),
            *fixture::seed::<Locket>([7; 32]).id().as_bytes(),
            *fixture::seed::<Host>([7; 32]).id().as_bytes(),
            *fixture::seed::<Component>([7; 32]).id().as_bytes(),
        ];
        assert_eq!(BTreeSet::from(ids).len(), ids.len());
    }

    #[test]
    fn the_key_round_trips_through_24_words() {
        let root = fixture::known_root();
        let words = root.words();
        let read = Seed::<Root>::from_words(&words).expect("the key's words");
        assert_eq!(read.id(), root.id());
        let mut swapped: Vec<&str> = words.split(' ').collect();
        swapped.swap(0, 1);
        let read = Seed::<Root>::from_words(&swapped.join(" "));
        assert_matches!(read, Err(Error::Mnemonic(Mnemonic::Checksum)));
    }
}
