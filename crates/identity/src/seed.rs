//! [`Seed`]: 32 secret bytes at one level of the hierarchy, and every key derived from them. A
//! seed derives its children by name, one ed25519 endpoint key, one AES-256-SIV sealing key and
//! one 32-byte key per purpose, each under its own BLAKE3 `derive_key` context.

use std::fmt;
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::Path;

use fs_err::os::unix::fs::OpenOptionsExt as _;
use iroh_base::SecretKey;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Cluster, Level, Parent, Root};
use crate::name::Name;
use crate::sealed::Sealed;

/// The BLAKE3 `derive_key` context of a seed's ed25519 endpoint key.
const ENDPOINT_KEY: &str = "belmont 2026-10-01 endpoint key";

/// The BLAKE3 `derive_key` context of a seed's 64-byte AES-256-SIV sealing key.
const SEALING_KEY: &str = "belmont 2026-10-01 sealing key";

/// The BLAKE3 `derive_key` context of a seed's purpose keys.
const PURPOSE_KEY: &str = "belmont 2026-11-18 purpose key";

/// 32 secret bytes at level `L` of the hierarchy, zeroized on drop.
///
/// Every key in a cluster derives from one `Seed<Root>` through BLAKE3's `derive_key`. A seed
/// derives the seeds of the next level by [`Name`] ([`Seed::child`]), one ed25519 endpoint key
/// ([`Seed::endpoint_key`]) and its public half ([`Seed::id`]), one AES-256-SIV key, which
/// [`Seed::seal`] and [`Seed::open`] use, and one 32-byte key per purpose ([`Seed::derive_key`]).
/// Derivation runs one way: computing a seed from its children or its keys is infeasible.
///
/// A seed has one owner, and moves or is borrowed. Its bytes leave the crate only inside a
/// [`Credential`](crate::Credential) or a new root seed file ([`Seed::create_new`]), and its
/// `Debug` output names its level alone.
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

    /// Returns the seed's bytes.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Returns this seed's ed25519 endpoint key, which its endpoint binds with.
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
        SecretKey::from_bytes(&derive(ENDPOINT_KEY, &[self.bytes.as_slice()]))
    }

    /// Returns this seed's id: the public half of [`Seed::endpoint_key`].
    ///
    /// # Examples
    ///
    /// A cluster seed computes the id of every host it derives:
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let three = cluster.child(&"dev-3".parse()?).id();
    /// let four = cluster.child(&"dev-4".parse()?).id();
    /// assert_ne!(three, four);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn id(&self) -> Id<L> {
        Id::new(self.endpoint_key().public())
    }

    /// Returns the 32-byte key this seed derives for `purpose`.
    ///
    /// The key is BLAKE3 `derive_key` under the crate's purpose key context over this seed's 32
    /// bytes followed by the purpose's bytes. The seed's fixed length makes each (seed, purpose)
    /// pair one distinct input, and the context separates every purpose key from the seed's
    /// endpoint key, its sealing key and its children. A key reveals neither the seed nor the key
    /// of another purpose.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let cluster = root.child(&"dev".parse()?);
    /// let tunnel = cluster.derive_key("tunnel");
    /// assert_eq!(tunnel, root.child(&"dev".parse()?).derive_key("tunnel"));
    /// assert_ne!(tunnel, cluster.derive_key("home"));
    /// assert_ne!(tunnel, root.child(&"prod".parse()?).derive_key("tunnel"));
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn derive_key(&self, purpose: &str) -> Zeroizing<[u8; 32]> {
        derive(PURPOSE_KEY, &[self.bytes.as_slice(), purpose.as_bytes()])
    }

    /// Seals `plaintext` under this seed, binding each part of `aad` as associated data.
    ///
    /// Each part is one RFC 5297 header, so `[a, b]` and the concatenation `[ab]` bind different
    /// data. AES-256-SIV is deterministic: one seed, one list of parts and one plaintext seal to
    /// one value. [`Seed::open`] on a seed of the same bytes, with the same parts, returns the
    /// plaintext.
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

    /// Opens `sealed` under this seed with `aad`: authenticates it and returns the plaintext in a
    /// buffer zeroized on drop.
    ///
    /// # Examples
    ///
    /// A cluster seals for one host, and that host's seed opens it:
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let sealed = cluster.child(&"dev-3".parse()?).seal(&[b"token"], b"hunter2");
    ///
    /// let host = cluster.child(&"dev-3".parse()?);
    /// assert_eq!(*host.open(&[b"token"], &sealed)?, b"hunter2");
    /// assert!(cluster.child(&"dev-4".parse()?).open(&[b"token"], &sealed).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Open`] when `sealed` was sealed under another seed or with other associated data,
    /// or was changed after sealing.
    pub fn open(&self, aad: &[&[u8]], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        sealed.open(&self.sealing_key(), aad)
    }

    /// Returns this seed's 64-byte AES-256-SIV key.
    fn sealing_key(&self) -> Zeroizing<[u8; 64]> {
        derive(SEALING_KEY, &[self.bytes.as_slice()])
    }
}

impl<L: Parent> Seed<L> {
    /// Derives the child seed named `name`.
    ///
    /// The child is BLAKE3 `derive_key` under [`Parent::CONTEXT`] over this seed's 32 bytes
    /// followed by the name's bytes. The seed's fixed length makes each (seed, name) pair one
    /// distinct input, and each level's context derives distinct children from one input at
    /// different levels.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Cluster, Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let dev: Seed<Cluster> = root.child(&"dev".parse()?);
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

impl Seed<Cluster> {
    /// How many endpoint keys the operator holds: one per `belmont` process running at once on a
    /// machine.
    pub const OPERATORS: usize = 16;

    /// Returns the operator's endpoint keys, in order: key `i` is the ed25519 key of the purpose
    /// key `operator/<i>`. Each key's public half is one of the operator's endpoint ids.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Cluster, Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let keys = cluster.operator_keys();
    /// assert_eq!(keys.len(), Seed::<Cluster>::OPERATORS);
    /// assert_eq!(keys[3].public(), cluster.operator_keys()[3].public());
    /// assert_ne!(keys[0].public(), keys[1].public());
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn operator_keys(&self) -> [SecretKey; Self::OPERATORS] {
        std::array::from_fn(|index| {
            SecretKey::from_bytes(&self.derive_key(&format!("operator/{index}")))
        })
    }
}

impl Seed<Root> {
    /// Returns a root seed of 32 bytes from the operating system's random source.
    ///
    /// The seed exists only in the returned value. [`Seed::create_new`] writes a new root seed
    /// file, and [`Seed::load`] reads one.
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
    /// newline, with mode 0600.
    ///
    /// The file opens as [`File::create_new`](std::fs::File::create_new) opens one, so a file
    /// already at `path` is refused and left as it is. The file and its directory entry are
    /// synced to disk before the seed is returned.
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
    /// assert_eq!(Seed::<Root>::load(&path)?.id(), root.id());
    /// assert!(Seed::<Root>::create_new(&path).is_err());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when a file exists at `path`, of kind
    /// [`AlreadyExists`](std::io::ErrorKind::AlreadyExists), and when the file fails to write or
    /// sync.
    ///
    /// # Panics
    ///
    /// Panics when the operating system's random source fails.
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let seed = Self::generate();
        let mut text = Zeroizing::new([b'\n'; 65]);
        hex::encode_to_slice(seed.as_bytes(), &mut text[..64])
            .expect("32 bytes encode to 64 hex characters");
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_slice())?;
        file.sync_all()?;
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs_err::File::open(directory)?.sync_all()?;
        Ok(seed)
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
    /// let root = Seed::<Root>::load(&path)?;
    /// assert_eq!(root.id(), Seed::<Root>::load(&path)?.id());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and [`Error::Seed`] when its contents are other
    /// than 64 hex characters.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let contents = Zeroizing::new(fs_err::read(path)?);
        let mut bytes = Zeroizing::new([0; 32]);
        hex::decode_to_slice(contents.trim_ascii(), bytes.as_mut_slice()).map_err(|_| {
            Error::Seed {
                path: path.to_owned(),
            }
        })?;
        Ok(Seed::new(bytes))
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
/// The hasher and the output reader hold copies of `material`, and both are zeroized on drop.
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

    use iroh_base::EndpointId;
    use proptest::prelude::*;

    use super::*;
    use crate::fixture::{self, ROOT};
    use crate::level::Cluster;

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
    }

    // The vector is computed with independent BLAKE3 and Ed25519 implementations (Python's
    // `blake3` and `cryptography`). It pins the two level contexts and the endpoint key context.
    #[test]
    fn derivation_matches_the_known_answer() {
        let cluster = fixture::known_root().child(&name("dev"));
        let host = cluster.child(&name("dev-3"));
        assert_eq!(
            cluster.id().to_string(),
            "5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae"
        );
        assert_eq!(
            host.id().to_string(),
            "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        );
    }

    // The vectors are b3sum's, independent of this crate:
    // `b3sum --derive-key "belmont 2026-11-18 purpose key"` over the bytes 0 to 31 followed by
    // the purpose.
    #[test]
    fn derive_key_matches_the_known_answer() {
        let root = fixture::known_root();
        assert_eq!(
            hex::encode(*root.derive_key("tunnel")),
            "2cf5a6a4292db9db0bf7b286698ed515fdafbd10a5aedafb1634c03413db8c6c"
        );
        assert_eq!(
            hex::encode(*root.derive_key("home")),
            "2a02602fa1242a1c629442feed1d04d1bc063c3dd0a107bcb69a4cf7316f973f"
        );
    }

    #[test]
    fn load_refuses_contents_other_than_a_seed() {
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
            let refusal = Seed::<Root>::load(&path).expect_err("contents other than a seed");
            assert!(matches!(refusal, Error::Seed { .. }), "{refusal}");
        }
        let refusal = Seed::<Root>::load(dir.path().join("absent")).expect_err("no file");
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
            Seed::<Root>::load(&path).expect("the seed").id(),
            created.id()
        );

        let refusal = Seed::<Root>::create_new(&path).expect_err("an existing file");
        assert!(
            matches!(&refusal, Error::Io(error) if error.kind() == io::ErrorKind::AlreadyExists),
            "{refusal}"
        );
        assert_eq!(
            Seed::<Root>::load(&path).expect("the seed").id(),
            created.id()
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
            let (cluster_a, cluster_b) = (root.child(&a), root.child(&b));
            let ids: [EndpointId; 6] = [
                root.id().into(),
                cluster_a.id().into(),
                cluster_b.id().into(),
                cluster_a.child(&a).id().into(),
                cluster_a.child(&b).id().into(),
                cluster_b.child(&a).id().into(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }

        // Distinct purposes on one seed and one purpose on distinct seeds derive distinct keys.
        // The empty purpose gives the input of the endpoint and sealing keys, and a name gives
        // the input of the child of that name, so the context alone separates those pairs.
        #[test]
        fn derive_key_separates_purposes_seeds_and_derivations(
            seed in any::<[u8; 32]>(),
            other in any::<[u8; 32]>(),
            purpose in any::<String>(),
            name in fixture::name(),
        ) {
            prop_assume!(seed != other && !purpose.is_empty() && purpose != name.as_str());
            let (seed, other) = (fixture::seed::<Root>(seed), fixture::seed::<Root>(other));
            let purpose_keys = [
                seed.derive_key(&purpose),
                seed.derive_key(name.as_str()),
                seed.derive_key(""),
                other.derive_key(&purpose),
            ];
            let endpoint_key = seed.endpoint_key().to_bytes();
            let sealing_key = seed.sealing_key();
            let (sealing_low, sealing_high) = sealing_key.split_at(32);
            let child = seed.child(&name);
            let keys: Vec<&[u8]> = purpose_keys
                .iter()
                .map(|key| key.as_slice())
                .chain([endpoint_key.as_slice(), sealing_low, sealing_high, child.as_bytes()])
                .collect();
            prop_assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
        }

        // One parent's bytes and one name derive a distinct child at each level: the level's
        // context is the only input that differs.
        #[test]
        fn derivation_separates_levels(parent in any::<[u8; 32]>(), name in fixture::name()) {
            let ids: [EndpointId; 2] = [
                fixture::seed::<Root>(parent).child(&name).id().into(),
                fixture::seed::<Cluster>(parent).child(&name).id().into(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }
    }
}
