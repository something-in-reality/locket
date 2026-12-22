//! [`Seed`] and the keys derived from it.

use std::fmt;
#[cfg(unix)]
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::Path;

use iroh_base::{SecretKey, Signature};
use zeroize::Zeroizing;

use crate::error::{Error, Mnemonic, Result};
use crate::id::Id;
use crate::level::{Component, Host, Level, Locket, Parent, Root};
use crate::name::Name;
use crate::sealed::Sealed;

/// 32 secret bytes at level `L` of the hierarchy, zeroized on drop.
///
/// Every persistent key in a locket is derived from one `Seed<Root>` with BLAKE3 `derive_key`. A
/// seed derives:
///
/// - the seeds of the next level, one for each [`Name`] ([`Seed::child`]);
/// - one ed25519 endpoint key ([`Seed::endpoint_key`]), whose public half is [`Seed::id`];
/// - one P-256 key that signs its principal's tokens ([`Seed::p256_key`]);
/// - one AES-256-SIV key ([`Seed::seal`], [`Seed::open`]);
/// - a secret of each [`Kind`] for each name ([`Seed::derive`]);
/// - at a host, the seed of each of its components ([`Seed::component`]).
///
/// Each key is derived under a context specific to the seed's level, so the same bytes at two
/// levels give distinct keys, except that a password depends on the bytes and its name alone.
/// Derivation is one-way: a seed cannot be computed from its children or its keys.
///
/// A seed implements neither `Clone` nor `Serialize`. Its bytes leave the crate only in a
/// [`Credential`](crate::Credential), a new root seed file ([`Seed::create_new`]), or the root's
/// words ([`Seed::words`]). `Debug` writes only its level.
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
    level: PhantomData<L>,
}

impl<L: Level> Seed<L> {
    /// Returns the seed of `bytes`.
    pub(crate) fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        Seed {
            bytes,
            level: PhantomData,
        }
    }

    /// Returns the seed whose 32 bytes are written in `text` as 64 hex characters, ignoring
    /// surrounding whitespace.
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
    /// Returns [`Error::Hex`] if `text` is not 64 hex characters.
    pub fn from_hex(text: &str) -> Result<Self> {
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(text.trim_ascii(), bytes.as_mut_slice()).map_err(|_| Error::Hex)?;
        Ok(Seed::new(bytes))
    }

    /// Returns the bytes of the seed.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Returns the ed25519 endpoint key of the seed.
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

    /// Returns the id of the seed, the public half of [`Seed::endpoint_key`].
    ///
    /// # Examples
    ///
    /// A locket seed can compute the id of every host derived from it:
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

    /// Returns the P-256 key of the seed: the key that signs its principal's OIDC tokens, and
    /// whose public half is given to an identity provider.
    ///
    /// The secret scalar is derived under a dedicated context from the context of the seed's
    /// level, the seed and a round byte. The round byte counts up from 0, and the first output
    /// that is a valid scalar of the curve, nonzero and below its order, is the key. No
    /// [`Seed::named_p256_key`] is equal to this key.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let nixos = host.component(&"nixos".parse()?);
    /// assert_ne!(nixos.p256_key().verifying_key(), host.p256_key().verifying_key());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn p256_key(&self) -> p256::ecdsa::SigningKey {
        self.p256(P256_KEY, &[])
    }

    /// Returns the P-256 key of the seed named `name`: the key that the principal signs with for
    /// that name, such as the key of an ACME account or a certificate.
    ///
    /// The secret scalar is derived under a dedicated context, distinct from that of
    /// [`Seed::p256_key`], from the context of the seed's level, the seed, the length of `name` as
    /// 8 bytes little-endian, `name`, and a round byte. The round byte counts up from 0, and the
    /// first output that is a valid scalar of the curve, nonzero and below its order, is the key.
    /// No name derives the key that signs the principal's tokens. [`SSH_HOST`] has a context of its
    /// own, without the name.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let edge = host.component(&"edge".parse()?);
    /// let public = |key: p256::ecdsa::SigningKey| *key.verifying_key();
    /// let one = public(edge.named_p256_key("example.org"));
    /// assert_eq!(one, public(edge.named_p256_key("example.org")));
    /// assert_ne!(one, public(edge.named_p256_key("mail.example.org")));
    /// assert_ne!(one, public(edge.p256_key()));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn named_p256_key(&self, name: &str) -> p256::ecdsa::SigningKey {
        if name == SSH_HOST {
            return self.p256(SSH_HOST_KEY, &[]);
        }
        let length = (name.len() as u64).to_le_bytes();
        self.p256(NAMED_P256_KEY, &[&length, name.as_bytes()])
    }

    /// Returns the secret of the seed's ed25519 key named `name`, its 32 bytes.
    ///
    /// The secret is derived under a dedicated context from the context of the seed's level, the
    /// seed and `name`. [`NIX_CACHE`] has a context of its own, without the name.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{NIX_CACHE, Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let nix = host.component(&"nix".parse()?);
    /// assert_eq!(*nix.named_ed25519_key(NIX_CACHE), *nix.named_ed25519_key(NIX_CACHE));
    /// assert_ne!(*nix.named_ed25519_key(NIX_CACHE), *nix.named_ed25519_key("another"));
    /// assert_ne!(*nix.named_ed25519_key(NIX_CACHE), *host.named_ed25519_key(NIX_CACHE));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn named_ed25519_key(&self, name: &str) -> Zeroizing<[u8; 32]> {
        let level = L::ENDPOINT_KEY.as_bytes();
        if name == NIX_CACHE {
            return derive(NIX_CACHE_KEY, &[level, self.bytes.as_slice()]);
        }
        derive(
            NAMED_ED25519_KEY,
            &[level, self.bytes.as_slice(), name.as_bytes()],
        )
    }

    /// Returns the seed's password named `name`, a secret that no person chooses: 32 bytes as 64
    /// lowercase hexadecimal digits, with no newline.
    ///
    /// The bytes are BLAKE3 `derive_key` under a dedicated context of the seed's 32 bytes followed
    /// by the name, so each host derives its own password of each name, and the root's key derives
    /// it again from the names of the locket and the host alone. The name [`egress`] gives a unit
    /// has a context of its own. The text is written into a string reserved up front, which never
    /// grows and is zeroized on drop.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let locket = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let host = locket.child(&"dev-3".parse()?);
    /// let password = host.password("rustic-password");
    /// assert_eq!(password.len(), 64);
    /// assert_eq!(*password, *locket.child(&"dev-3".parse()?).password("rustic-password"));
    /// assert_ne!(*password, *locket.child(&"dev-4".parse()?).password("rustic-password"));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn password(&self, name: &str) -> Zeroizing<String> {
        use std::fmt::Write as _;

        let bytes: Zeroizing<[u8; 32]> = match name.strip_prefix(EGRESS) {
            Some(unit) => {
                let length = (unit.len() as u64).to_le_bytes();
                let level = L::ENDPOINT_KEY.as_bytes();
                let material = [level, self.bytes.as_slice(), &length, unit.as_bytes()];
                derive(EGRESS_TOKEN, &material)
            }
            None => self.derived(PASSWORD, name),
        };
        let mut text = Zeroizing::new(String::with_capacity(2 * bytes.len()));
        for byte in bytes.iter() {
            write!(text, "{byte:02x}").expect("a string accepts every write");
        }
        text
    }

    /// Returns the bytes of the seed's secret `name` of `kind`: [`Seed::named_ed25519_key`]'s, the
    /// secret scalar of [`Seed::named_p256_key`]'s, or the text of [`Seed::password`]'s. Two names
    /// or two kinds give unrelated secrets.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Kind, Root, SSH_HOST, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let shell = host.component(&"shell".parse()?);
    /// let scalar = shell.derive(SSH_HOST, Kind::P256);
    /// let key = p256::ecdsa::SigningKey::from_slice(&scalar).expect("a scalar");
    /// assert_eq!(key, shell.named_p256_key(SSH_HOST));
    /// assert_ne!(scalar, shell.derive(SSH_HOST, Kind::Ed25519));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn derive(&self, name: &str, kind: Kind) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(match kind {
            Kind::Ed25519 => self.named_ed25519_key(name).to_vec(),
            Kind::P256 => self.named_p256_key(name).to_bytes().to_vec(),
            Kind::Password => self.password(name).as_bytes().to_vec(),
        })
    }

    /// Returns the P-256 key whose secret scalar is the first valid scalar of the curve derived
    /// under `context` from the level's context, the seed, `material` and a round byte counting
    /// up from 0.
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
    /// Each part is a separate RFC 5297 header, so `[a, b]` and `[ab]` are different associated
    /// data. Sealing is deterministic: the same seed, parts and plaintext give the same value.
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
    /// Panics if `aad` has more than 126 parts, the limit of S2V in RFC 5297.
    #[must_use]
    pub fn seal(&self, aad: &[&[u8]], plaintext: &[u8]) -> Sealed {
        Sealed::seal(&self.sealing_key(), aad, plaintext)
    }

    /// Opens `sealed` with `aad` and returns the plaintext, which is zeroized on drop.
    ///
    /// # Examples
    ///
    /// A locket seals a value for one host, and only that host's seed opens it:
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
    /// Returns [`Error::Open`] if `sealed` fails authentication under this seed and `aad`.
    pub fn open(&self, aad: &[&[u8]], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.sealing_key(), aad)
    }

    /// Returns the 64-byte AES-256-SIV key of this seed.
    fn sealing_key(&self) -> Zeroizing<[u8; 64]> {
        derive(L::SEALING_KEY, &[self.bytes.as_slice()])
    }

    /// Returns the 32 bytes that the seed derives from `name` under `context`: a child's seed, a
    /// component's, or a host's secret. Each kind of value derived from a name has its own
    /// context.
    fn derived(&self, context: &'static str, name: &str) -> Zeroizing<[u8; 32]> {
        derive(context, &[self.bytes.as_slice(), name.as_bytes()])
    }
}

impl<L: Parent> Seed<L> {
    /// Derives the child seed named `name`.
    ///
    /// The child is BLAKE3 `derive_key` under [`Parent::CONTEXT`] of the seed's 32 bytes followed
    /// by the name. Because the seed has a fixed length, each (seed, name) pair is a distinct
    /// input, and the context separates the levels.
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
        Seed::new(self.derived(L::CONTEXT, name.as_str()))
    }
}

// Every key, id and sealed value derives from these bytes.

/// The BLAKE3 `derive_key` context of a component's seed, which the host derives from the
/// component's name.
const COMPONENT: &str = "locket 2026-12-04 unit seed";

/// The context of a seed's P-256 key, which signs its principal's tokens. The level's context
/// is also part of the input.
const P256_KEY: &str = "locket 2026-12-11 p256 key";

/// The context of a seed's named P-256 keys. The level's context is also part of the input.
const NAMED_P256_KEY: &str = "locket 2026-12-12 named p256 key";

/// The context of a seed's named ed25519 keys. The level's context is also part of the input.
const NAMED_ED25519_KEY: &str = "locket 2026-12-22 named ed25519 key";

/// The context of a seed's ed25519 key [`NIX_CACHE`]. The level's context is also part of the
/// input.
const NIX_CACHE_KEY: &str = "locket 2026-12-19 nix cache key";

/// The context of a seed's password for a unit ([`egress`]). The level's context and the unit's
/// name are also part of the input.
const EGRESS_TOKEN: &str = "locket 2026-12-20 egress token";

/// The context of a seed's P-256 key [`SSH_HOST`]. The level's context and a round byte are also
/// part of the input.
const SSH_HOST_KEY: &str = "locket 2026-12-20 ssh host key";

/// The context of a seed's passwords, but for a unit's.
const PASSWORD: &str = "locket 2026-12-20 host secret";

/// The name of the ed25519 key with which a component signs the narinfo of a nix binary cache.
pub const NIX_CACHE: &str = "nix-cache";

/// The name of the P-256 key that is the host key of a host's sshd.
pub const SSH_HOST: &str = "ssh-host";

/// What the name of a unit's password begins with ([`egress`]).
const EGRESS: &str = "egress/";

/// Returns the name of the password with which the unit `unit` of a host's software authenticates
/// to the edge's proxy: `egress/<unit>`.
#[must_use]
pub fn egress(unit: &Name) -> String {
    format!("{EGRESS}{unit}")
}

/// What a secret that a seed derives by a name is ([`Seed::derive`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// An ed25519 key's secret, 32 bytes.
    Ed25519,
    /// A P-256 key's secret scalar, 32 bytes.
    P256,
    /// A password: 64 lowercase hexadecimal digits.
    Password,
}

impl Seed<Locket> {
    /// Returns the locket's ed25519 signature of `message` by its endpoint key, which the
    /// locket's id verifies ([`Id::verify`]).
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
    /// The component's seed is BLAKE3 `derive_key` under a dedicated context of the host seed's
    /// 32 bytes followed by the name. The command can therefore compute a component's id from the
    /// root seed in the same way as a host's id, and a component, which has only its own seed,
    /// cannot derive any of its host's keys.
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
}

/// The most bytes of a root's words ([`Seed::words`]): 24 BIP-39 English words of at most 8
/// letters, each followed by a space but the last.
const WORDS: usize = 24 * 9 - 1;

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
    /// Panics if the operating system's random source fails.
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
    /// As with [`File::create_new`](std::fs::File::create_new), an existing file at `path` causes
    /// an error and is left unchanged. The file and its directory entry are synced before this
    /// function returns: on Linux by `fsync`, and on macOS, where `locket key` also runs, by
    /// `fcntl(F_FULLFSYNC)`, which APFS accepts on a directory. The tests run on Linux alone, so
    /// no test syncs a directory on macOS.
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
    /// Returns [`Error::Io`] if the file cannot be written, with kind
    /// [`AlreadyExists`](std::io::ErrorKind::AlreadyExists) if a file exists at `path`.
    ///
    /// # Panics
    ///
    /// Panics if the operating system's random source fails.
    #[cfg(unix)]
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        let seed = Self::generate();
        seed.write_new(path)?;
        Ok(seed)
    }

    /// Writes the seed to a new file at `path`, in the same way as [`Seed::create_new`].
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
    /// Returns [`Error::Io`] if the file cannot be written, with kind
    /// [`AlreadyExists`](std::io::ErrorKind::AlreadyExists) if a file exists at `path`.
    ///
    /// # Panics
    ///
    /// Never panics: 32 bytes encode to 64 hex characters.
    #[cfg(unix)]
    pub fn write_new(&self, path: impl AsRef<Path>) -> Result<()> {
        use fs_err::os::unix::fs::OpenOptionsExt as _;

        let path = path.as_ref();
        let mut text = Zeroizing::new([b'\n'; 65]);
        hex::encode_to_slice(self.as_bytes(), &mut text[..64])
            .expect("32 bytes encode to 64 hex characters");
        let directory = match path.parent() {
            Some(directory) if !directory.as_os_str().is_empty() => directory,
            _ => Path::new("."),
        };
        fs_err::create_dir_all(directory)?;
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_slice())?;
        file.sync_all()?;
        fs_err::File::open(directory)?.sync_all()?;
        Ok(())
    }

    /// Returns the seed as 24 BIP-39 English words separated by spaces, with its 32 bytes as the
    /// mnemonic's entropy, followed by the checksum. The words are written into a string reserved
    /// up front for the longest 24 words, so it never grows and leaves no copy of them behind.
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
    ///
    /// # Panics
    ///
    /// Never panics: any 32 bytes are the entropy of a 24-word mnemonic.
    #[must_use]
    pub fn words(&self) -> Zeroizing<String> {
        let mnemonic = Zeroizing::new(
            bip39::Mnemonic::from_entropy(self.as_bytes())
                .expect("32 bytes are a BIP-39 entropy of 24 words"),
        );
        let mut words = Zeroizing::new(String::with_capacity(WORDS));
        for (index, word) in mnemonic.words().enumerate() {
            if index > 0 {
                words.push(' ');
            }
            words.push_str(word);
        }
        words
    }

    /// Returns the seed of 24 BIP-39 English `words`, as returned by [`Seed::words`], separated
    /// by ASCII whitespace.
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
    /// Returns [`Error::Mnemonic`] with [`Mnemonic::Count`] if there are not exactly 24 words,
    /// even if they are a valid shorter BIP-39 phrase, [`Mnemonic::Unknown`] if a word is not in
    /// the list, and [`Mnemonic::Checksum`] if the checksum does not match.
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

    /// Reads the root seed from the file at `path`: 64 hex characters, ignoring surrounding ASCII
    /// whitespace.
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
    /// assert_eq!(root.id(), Seed::<Root>::from_hex(&"07".repeat(32))?.id());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the file cannot be read, and [`Error::Seed`] if it does not
    /// contain a seed.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let contents = Zeroizing::new(fs_err::read(path)?);
        let invalid = || Error::Seed {
            path: path.to_owned(),
        };
        let text = std::str::from_utf8(&contents).map_err(|_| invalid())?;
        Seed::from_hex(text).map_err(|_| invalid())
    }
}

impl<L: Level> fmt::Debug for Seed<L> {
    /// Writes the level and omits the bytes: `Seed<Host> { .. }`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Seed<{}> {{ .. }}", L::NAME)
    }
}

/// Returns `N` bytes of BLAKE3 `derive_key` output under `context` for the concatenation of
/// `material`.
///
/// The hasher and the output reader, which contain copies of `material`, are zeroized on drop.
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
    use std::io;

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
        // Siblings, cousins, the same name at two depths, and the root each have a distinct
        // endpoint.
        #[test]
        fn derivation_separates_paths(
            root in any::<[u8; 32]>(),
            a in any::<Name>(),
            b in any::<Name>(),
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

        // A seed's endpoint key, the two halves of its sealing key and its child all differ. The
        // endpoint and sealing keys have the same input, the seed, and differ only by context.
        #[test]
        fn derivation_separates_keys_and_children(seed in any::<[u8; 32]>(), name in any::<Name>()) {
            let seed = fixture::seed::<Root>(seed);
            let endpoint_key = seed.endpoint_key().to_bytes();
            let sealing_key = seed.sealing_key();
            let (sealing_low, sealing_high) = sealing_key.split_at(32);
            let child = seed.child(&name);
            let keys: [&[u8]; 4] =
                [endpoint_key.as_slice(), sealing_low, sealing_high, child.as_bytes()];
            prop_assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
        }

        // Each component of a host has a distinct endpoint, which also differs from the host's,
        // because the component's seed is derived under a dedicated context.
        #[test]
        fn derivation_separates_a_hosts_components(
            seed in any::<[u8; 32]>(),
            a in any::<Name>(),
            b in any::<Name>(),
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

        // The same parent bytes and name derive a distinct child at each level, although the
        // level's context is the only input that differs.
        #[test]
        fn derivation_separates_levels(parent in any::<[u8; 32]>(), name in any::<Name>()) {
            let ids: [PublicKey; 2] = [
                fixture::seed::<Root>(parent).child(&name).endpoint_key().public(),
                fixture::seed::<Locket>(parent).child(&name).endpoint_key().public(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }
    }

    proptest! {
        // Any 32 bytes encode as 24 words and decode back to the same bytes.
        #[test]
        fn words_round_trip(bytes in any::<[u8; 32]>()) {
            let root = fixture::seed::<Root>(bytes);
            let read = Seed::<Root>::from_words(&root.words()).expect("the words");
            prop_assert_eq!(read.as_bytes(), &bytes);
        }

        // The words of any seed fit the string reserved for them, which therefore never grows.
        #[test]
        fn the_words_are_written_into_a_string_that_never_grows(bytes in any::<[u8; 32]>()) {
            let words = fixture::seed::<Root>(bytes).words();
            prop_assert!(words.len() <= WORDS);
            prop_assert_eq!(words.capacity(), WORDS);
        }
    }

    // The ids were computed with Python's `blake3` and `cryptography` from the known-answer root.
    // They pin the seed context and endpoint key context of each level, so that no change can
    // re-key a host.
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

    // The secrets, derived from the known-answer root, pin each name's context and the encoding of
    // its material, so that no change can re-key a builder's cache, a unit's token or a host's
    // sshd.
    #[test]
    fn each_name_with_its_own_context_derives_its_known_secret() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let derived = |component: &str, named: &str, kind| {
            host.component(&name(component))
                .derive(named, kind)
                .to_vec()
        };
        assert_eq!(
            hex::encode(derived("nix", NIX_CACHE, Kind::Ed25519)),
            "c840d30e2e696798bb81350ba7bc101a05d4200104476ab90991be59af8cce08"
        );
        assert_eq!(
            derived("edge", &egress(&name("stalwart")), Kind::Password),
            b"46fd3d3eb45f8632a0f0241ff3101b80d0939eafe5ac98b2579159aee6a9a556"
        );
        assert_eq!(
            hex::encode(derived("shell", SSH_HOST, Kind::P256)),
            "c26b36d5cb46a57fd57dc696ad124f7e7575ac630f7b2cf805ff2faebfaf61f6"
        );
    }

    proptest! {
        #[test]
        fn two_names_and_two_kinds_give_unrelated_secrets(
            seed in any::<[u8; 32]>(), one in "[a-z/-]{0,12}", two in "[a-z/-]{0,12}",
        ) {
            prop_assume!(one != two);
            let component = fixture::seed::<Component>(seed);
            let mut distinct = BTreeSet::new();
            for named in [one.as_str(), two.as_str(), NIX_CACHE, SSH_HOST] {
                for kind in [Kind::Ed25519, Kind::P256, Kind::Password] {
                    distinct.insert(component.derive(named, kind).to_vec());
                }
            }
            let named = BTreeSet::from([one.as_str(), two.as_str(), NIX_CACHE, SSH_HOST]);
            prop_assert_eq!(distinct.len(), 3 * named.len());
        }
    }

    /// Returns the public half of `key` as the `x` and `y` of its JWK.
    fn coordinates(key: &p256::ecdsa::SigningKey) -> (String, String) {
        let jwk: serde_json::Value = serde_json::from_str(&crate::jwk(key)).expect("a JWK");
        let coordinate = |name: &str| jwk[name].as_str().expect("a coordinate").to_owned();
        (coordinate("x"), coordinate("y"))
    }

    // The coordinates were computed with Python's `blake3` and `cryptography` from the
    // known-answer root. They pin the named key's context and the encoding of its name, so that
    // no change can re-key a certificate or an account.
    #[test]
    fn a_named_key_derives_its_known_public_half() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        let edge = host.component(&name("edge"));
        let named = (
            "n15IcrIRME1DJvhJG2FF7h7NhtlipyxEg6wnN84C9u4".to_owned(),
            "NCuFkrcPPEDiutIRv3UFcVeJkB64adNWQ6Y-5u8kyNY".to_owned(),
        );
        assert_eq!(coordinates(&edge.named_p256_key("example.org")), named);
        let token = (
            "JDqFE3bMHl0_IqbMSQmj-h37IyPbYEU9ly1x_mW_IAA".to_owned(),
            "BRsbwK0xsjOOymj8JTGgr6BsFAU5uJGHCB9Qr-Gggkg".to_owned(),
        );
        assert_eq!(coordinates(&edge.p256_key()), token);
    }

    #[test]
    fn two_names_give_two_keys() {
        let edge = fixture::seed::<Component>([7; 32]);
        let keys = ["example.org", "mail.example.org", "account", ""]
            .map(|name| *edge.named_p256_key(name).verifying_key());
        assert_eq!(
            BTreeSet::from(keys.map(|key| key.to_sec1_bytes())).len(),
            keys.len()
        );
    }

    // The password was computed with `b3sum --derive-key` from the known-answer root, through the
    // locket's and the host's seeds. It pins the password's context, the encoding of its name and
    // its text, so that no change can alter a password a host already uses, such as a backup's.
    #[test]
    fn a_hosts_password_derives_its_known_text() {
        let host = fixture::known_root()
            .child(&name("dev"))
            .child(&name("dev-3"));
        assert_eq!(
            *host.password("rustic-password"),
            "d834e20c0409147aa93e3334a2e2a7305a8b654f2f3f7c20f6e05aea5e5c8993"
        );
    }

    #[test]
    fn each_host_derives_its_own_password_of_each_name() {
        let locket = fixture::known_root().child(&name("dev"));
        let secret = |host: &str, named: &str| locket.child(&name(host)).password(named);
        let secrets = [
            secret("dev-3", "rustic-password"),
            secret("dev-4", "rustic-password"),
            secret("dev-3", "git-token"),
        ];
        let distinct: BTreeSet<&str> = secrets.iter().map(|secret| secret.as_str()).collect();
        assert_eq!(distinct.len(), secrets.len());
    }

    #[test]
    fn one_name_on_two_hosts_gives_two_keys() {
        let locket = fixture::known_root().child(&name("dev"));
        let key = |host: &str| {
            let edge = locket.child(&name(host)).component(&name("edge"));
            *edge.named_p256_key("example.org").verifying_key()
        };
        assert_ne!(key("dev-3"), key("dev-4"));
    }

    proptest! {
        // A named key is derived under a dedicated context, so no name gives the key that signs
        // the principal's tokens.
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
        let read = Seed::<Root>::from_words(&root.words()).expect("the key's words");
        assert_eq!(read.id(), root.id());
    }

    #[test]
    fn two_swapped_words_fail_the_checksum() {
        let words = fixture::known_root().words();
        let mut swapped: Vec<&str> = words.split(' ').collect();
        swapped.swap(0, 1);
        let read = Seed::<Root>::from_words(&swapped.join(" "));
        assert_matches!(read, Err(Error::Mnemonic(Mnemonic::Checksum)));
    }

    proptest! {
        // A word outside the BIP-39 English list is refused by its position, counted from 1.
        #[test]
        fn an_unknown_word_is_refused_at_its_position(bytes in any::<[u8; 32]>(), index in 0..24_usize) {
            let words = fixture::seed::<Root>(bytes).words();
            let mut words: Vec<&str> = words.split(' ').collect();
            words[index] = "locket";
            let read = Seed::<Root>::from_words(&words.join(" "));
            prop_assert!(
                matches!(read, Err(Error::Mnemonic(Mnemonic::Unknown { position })) if position == index + 1),
                "{read:?}",
            );
        }

        // Text that is not 64 hex characters is not a seed.
        #[test]
        fn text_other_than_64_hex_characters_is_refused(text in "[0-9a-f]{0,63}|[0-9a-f]{65,80}|[0-9a-f]{0,63}[g-z][0-9a-f]{0,63}") {
            let read = Seed::<Root>::from_hex(&text);
            prop_assert!(matches!(read, Err(Error::Hex)), "{read:?}");
        }
    }

    #[test]
    fn a_seed_file_without_a_seed_is_refused_by_its_path() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("root.seed");
        std::fs::write(&path, "not a seed\n").expect("writing the file");
        let read = Seed::<Root>::read(&path);
        assert_matches!(&read, Err(Error::Seed { path: refused }) if *refused == path);
        let message = read.expect_err("a refused file").to_string();
        assert!(!message.contains("not a seed"), "{message}");
    }

    #[test]
    fn a_missing_seed_file_is_not_found() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let read = Seed::<Root>::read(dir.path().join("root.seed"));
        assert_matches!(read, Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound);
    }

    #[test]
    fn a_seed_is_not_written_over_an_existing_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("root.seed");
        std::fs::write(&path, "existing\n").expect("writing the file");
        let written = fixture::known_root().write_new(&path);
        assert_matches!(written, Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file"),
            "existing\n"
        );
    }
}
