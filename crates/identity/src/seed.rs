//! [`Seed`]: 32 secret bytes at one level of the hierarchy, and every key derived from them. A
//! seed derives its children by name, one ed25519 endpoint key and one AES-256-SIV sealing key,
//! and the root derives a [`ReadKey`] per repository name, each under its own BLAKE3
//! `derive_key` context. The root's endpoint key signs in SSH's form.

use std::fmt;
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::Path;

use fs_err::os::unix::fs::OpenOptionsExt as _;
use iroh_base::SecretKey;
use ssh_key::private::Ed25519Keypair;
use ssh_key::{HashAlg, PrivateKey, SshSig};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::level::{Level, Parent, Root};
use crate::name::Name;
use crate::read_key::ReadKey;
use crate::sealed::Sealed;

/// The BLAKE3 `derive_key` context of a seed's ed25519 endpoint key.
const ENDPOINT_KEY: &str = "belmont 2026-10-01 endpoint key";

/// The BLAKE3 `derive_key` context of a seed's 64-byte AES-256-SIV sealing key.
const SEALING_KEY: &str = "belmont 2026-10-01 sealing key";

/// The BLAKE3 `derive_key` context of a read key, which the root derives per repository name.
const READ_KEY: &str = "belmont 2026-10-01 read key";

/// 32 secret bytes at level `L` of the hierarchy, zeroized on drop.
///
/// Every key in a cluster derives from one `Seed<Root>` through BLAKE3's `derive_key`. A seed
/// derives the seeds of the next level by [`Name`] ([`Seed::child`]), one ed25519 endpoint key
/// ([`Seed::endpoint_key`]) and its public half ([`Seed::id`]), and one AES-256-SIV key, which
/// [`Seed::seal`] and [`Seed::open`] use. Derivation runs one way: computing a seed from its
/// children or its keys is infeasible.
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

    /// Returns this seed's ed25519 endpoint key, which its endpoint binds with. Its persisted form
    /// is a [`Format`], as a service receives its key.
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
        SecretKey::from_bytes(&self.endpoint_seed())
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

    /// Returns this seed's ed25519 endpoint key as its 32 secret bytes, RFC 8032's private key.
    fn endpoint_seed(&self) -> Zeroizing<[u8; 32]> {
        derive(ENDPOINT_KEY, &[self.bytes.as_slice()])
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

impl Seed<Root> {
    /// Derives the read key named `name`: the ed25519 key a repository registers for read access.
    ///
    /// The key is BLAKE3 `derive_key` under its own context over the root's 32 bytes followed by
    /// the name's bytes, so each name derives its own key, and holding one reveals neither the
    /// root nor another name's key.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let infra = root.read_key(&"infra".parse()?);
    /// assert_eq!(infra.public_key(), root.read_key(&"infra".parse()?).public_key());
    /// assert_ne!(infra.public_key(), root.read_key(&"belmont".parse()?).public_key());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// Only the root derives a read key:
    ///
    /// ```compile_fail,E0599
    /// use identity::{Root, Seed};
    ///
    /// let cluster = Seed::<Root>::generate().child(&"dev".parse()?);
    /// let key = cluster.read_key(&"infra".parse()?);
    /// # Ok::<(), identity::Error>(())
    /// ```
    #[must_use]
    pub fn read_key(&self, name: &Name) -> ReadKey {
        ReadKey::new(derive(
            READ_KEY,
            &[self.bytes.as_slice(), name.as_str().as_bytes()],
        ))
    }

    /// Signs `message` with the root's endpoint key as an SSH signature (OpenSSH's SSHSIG) under
    /// `namespace`, over the message's SHA-512 digest.
    ///
    /// Every signature begins with SSHSIG's preamble and names its namespace, so a signature made
    /// for one namespace verifies in no other. [`Id::verify`] checks one.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    ///
    /// let root = Seed::<Root>::generate();
    /// let message = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n";
    /// let signature = root.sign("git", message);
    /// root.id().verify("git", message, &signature)?;
    /// assert!(root.id().verify("file", message, &signature).is_err());
    /// # Ok::<(), identity::Error>(())
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `namespace` is empty, which SSHSIG refuses.
    #[must_use]
    pub fn sign(&self, namespace: &str, message: &[u8]) -> SshSig {
        PrivateKey::from(self)
            .sign(namespace, HashAlg::Sha512, message)
            .expect("an ed25519 key signs under a non-empty namespace")
    }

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

/// Returns the root's endpoint key in SSH's form: the key a repository registers for write access,
/// which authenticates a push as the root and signs its commits.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use ssh_key::{PrivateKey, PublicKey};
///
/// let root = Seed::<Root>::generate();
/// assert_eq!(PrivateKey::from(&root).public_key(), &PublicKey::from(root.id()));
/// ```
impl From<&Seed<Root>> for PrivateKey {
    fn from(root: &Seed<Root>) -> Self {
        PrivateKey::from(Ed25519Keypair::from_seed(&root.endpoint_seed()))
    }
}

/// An endpoint key as its format writes it: the ed25519 secret key's 32 bytes, as the daemon hands
/// each service its own key.
impl Format for SecretKey {
    const NAME: &'static str = "an endpoint key";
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
    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::Index;
    use ssh_key::{LineEnding, PublicKey};

    use super::*;
    use crate::fixture::{self, ROOT};
    use crate::level::{Cluster, Host};

    // Whether verification refused with a signature error.
    fn refused(verified: &Result<()>) -> bool {
        matches!(verified, Err(Error::Signature { .. }))
    }

    // The message the signing vector is made over: the first line of a commit object.
    const MESSAGE: &[u8] = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n";

    // The SSHSIG of `MESSAGE` under namespace `git` by the known-answer root's endpoint key,
    // framed by hand from OpenSSH's PROTOCOL.sshsig over Python's `blake3` and `cryptography`
    // Ed25519, and accepted by `ssh-keygen -Y verify` (OpenSSH_10.0p2).
    const SIGNATURE: &str = "\
-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAg42Oj2SwoezO/zioVW0eaouEEZf
Qp5ldKRxlI7OVjA2cAAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5
AAAAQNMWc41/QhlKxlAEvvETlCz9a2Ied+cIWd9ElKIg5Gc1yS79G3CGZIbk1weIT7f/W5
H/nWMZKnZ4HDkcesTOXgg=
-----END SSH SIGNATURE-----
";

    fn name(text: &str) -> Name {
        text.parse().expect("a DNS label")
    }

    // The vector is computed with independent BLAKE3 and Ed25519 implementations (Python's
    // `blake3` and `cryptography`). It pins the three level contexts and the endpoint key context.
    #[test]
    fn derivation_matches_the_known_answer() {
        let cluster = fixture::known_root().child(&name("dev"));
        let host = cluster.child(&name("dev-3"));
        let service = host.child(&name("log"));
        assert_eq!(
            cluster.id().to_string(),
            "5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae"
        );
        assert_eq!(
            host.id().to_string(),
            "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        );
        assert_eq!(
            service.id().to_string(),
            "440ddc9ff711b128ab68d1d07bdc066e1321c94520b9f0312b0adee649982243"
        );
    }

    #[test]
    fn signature_matches_the_known_answer() {
        let root = fixture::known_root();
        let signature = root.sign("git", MESSAGE);
        assert_eq!(
            signature.to_pem(LineEnding::LF).expect("a PEM signature"),
            SIGNATURE
        );
        let known: SshSig = SIGNATURE.parse().expect("the vector parses");
        root.id()
            .verify("git", MESSAGE, &known)
            .expect("the vector verifies");
    }

    // The root's id in SSH's form, as Python's encoding of RFC 4253 section 6.6 writes it.
    #[test]
    fn id_in_ssh_form_matches_the_known_answer() {
        let root = fixture::known_root();
        let public = PublicKey::from(root.id());
        assert_eq!(
            public.to_openssh().expect("an OpenSSH public key"),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIONjo9ksKHszv84qFVtHmqLhBGX0KeZXSkcZSOzlYwNn"
        );
        assert_eq!(PrivateKey::from(&root).public_key(), &public);
    }

    // An endpoint key's bytes are the version, then the 32 bytes as postcard writes bytes: their
    // length, then the bytes. They read back to the same key.
    #[test]
    fn endpoint_key_encodes_as_its_secret_bytes() {
        let key = fixture::known_root().child(&name("dev")).endpoint_key();
        let bytes = Zeroizing::new(key.encode());
        assert_eq!(bytes.len(), 2 + 32);
        assert_eq!(&bytes[..2], [0, 32]);
        assert_eq!(&bytes[2..], &key.to_bytes());
        let read = SecretKey::decode(&bytes).expect("the key decodes");
        assert_eq!(read.public(), key.public());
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
        let service = root
            .child(&name("dev"))
            .child(&name("dev-3"))
            .child(&name("log"));
        assert_eq!(format!("{service:?}"), "Seed<Service> { .. }");
    }

    proptest! {
        // Siblings, cousins, one name at three depths, and the root each have their own endpoint.
        #[test]
        fn derivation_separates_paths(
            root in any::<[u8; 32]>(),
            a in fixture::name(),
            b in fixture::name(),
        ) {
            prop_assume!(a != b);
            let root = fixture::seed::<Root>(root);
            let (cluster_a, cluster_b) = (root.child(&a), root.child(&b));
            let ids: [EndpointId; 7] = [
                root.id().into(),
                cluster_a.id().into(),
                cluster_b.id().into(),
                cluster_a.child(&a).id().into(),
                cluster_a.child(&b).id().into(),
                cluster_b.child(&a).id().into(),
                cluster_a.child(&a).child(&a).id().into(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }

        #[test]
        fn signature_round_trips(seed in any::<[u8; 32]>(), message in vec(any::<u8>(), 0..256)) {
            let seed = fixture::seed::<Root>(seed);
            let signature = seed.sign("git", &message);
            let pem = signature.to_pem(LineEnding::LF).expect("a PEM signature");
            let read: SshSig = pem.parse().expect("the PEM parses");
            prop_assert!(seed.id().verify("git", &message, &read).is_ok());
        }

        #[test]
        fn flipped_bit_fails_to_verify(
            seed in any::<[u8; 32]>(),
            message in vec(any::<u8>(), 1..256),
            index in any::<Index>(),
            bit in 0..8u8,
        ) {
            let seed = fixture::seed::<Root>(seed);
            let signature = seed.sign("git", &message);
            let mut flipped = message.clone();
            let at = index.index(flipped.len());
            flipped[at] ^= 1 << bit;
            let refusal = seed.id().verify("git", &flipped, &signature);
            prop_assert!(refused(&refusal), "{refusal:?}");
        }

        #[test]
        fn other_namespace_fails_to_verify(
            seed in any::<[u8; 32]>(),
            message in vec(any::<u8>(), 0..256),
            namespace in "[a-z]{1,8}",
        ) {
            prop_assume!(namespace != "git");
            let seed = fixture::seed::<Root>(seed);
            let signature = seed.sign("git", &message);
            let refusal = seed.id().verify(&namespace, &message, &signature);
            prop_assert!(refused(&refusal), "{refusal:?}");
            let signature = seed.sign(&namespace, &message);
            let refusal = seed.id().verify("git", &message, &signature);
            prop_assert!(refused(&refusal), "{refusal:?}");
        }

        #[test]
        fn other_id_fails_to_verify(
            seed in any::<[u8; 32]>(),
            other in any::<[u8; 32]>(),
            message in vec(any::<u8>(), 0..256),
        ) {
            prop_assume!(seed != other);
            let signature = fixture::seed::<Root>(seed).sign("git", &message);
            let refusal = fixture::seed::<Root>(other).id().verify("git", &message, &signature);
            prop_assert!(refused(&refusal), "{refusal:?}");
        }

        // Each name derives its own read key, distinct from the root's endpoint key and from the
        // endpoint key of the cluster the same name derives.
        #[test]
        fn read_key_separates_names_and_derivations(
            root in any::<[u8; 32]>(),
            a in fixture::name(),
            b in fixture::name(),
        ) {
            prop_assume!(a != b);
            let root = fixture::seed::<Root>(root);
            let ed25519 = |key: PublicKey| key.key_data().ed25519().expect("an ed25519 key").0;
            let keys = [
                ed25519(root.read_key(&a).public_key()),
                ed25519(root.read_key(&b).public_key()),
                *EndpointId::from(root.id()).as_bytes(),
                *EndpointId::from(root.child(&a).id()).as_bytes(),
            ];
            prop_assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
        }

        // One parent's bytes and one name derive a distinct child at each level: the level's
        // context is the only input that differs.
        #[test]
        fn derivation_separates_levels(parent in any::<[u8; 32]>(), name in fixture::name()) {
            let ids: [EndpointId; 3] = [
                fixture::seed::<Root>(parent).child(&name).id().into(),
                fixture::seed::<Cluster>(parent).child(&name).id().into(),
                fixture::seed::<Host>(parent).child(&name).id().into(),
            ];
            prop_assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
        }
    }
}
