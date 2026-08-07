//! identity — the seed hierarchy: a root mints clusters, a cluster mints
//! hosts, and every seed holds one identity. Each level is a BLAKE3 key
//! derivation of its parent, so the operator mints from the root what a host mints
//! from its credential and the two always agree.
//!
//! One identity per citizen: the ed25519 endpoint key is the dial target, the
//! attribution key, the membership entry, and the sealing target — age carries
//! it as an `ssh-ed25519` recipient and performs the conversion itself, so no
//! second key and no second public half exists.
//!
//! One mechanism, recursive: [`Level`] is sealed and carries the derivation
//! context a parent mints it under; [`Parent`] names a level's child.
//! [`Seed::child`] and [`Seed::endpoint_key`] are written once and every level
//! gets them. [`Host`] terminates the chain by holding no [`Parent`] impl —
//! the fence is the absence of a trait, not a bespoke method set. Adding a
//! level is a marker enum, a label and a `Child` line.

mod name;

use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use ssh_key::public::Ed25519PublicKey;
use ssh_key::{LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

pub use iroh_base::{EndpointId, SecretKey};
pub use name::Name;

/// A level of the hierarchy. Sealed: the hierarchy is closed to extension
/// from outside.
pub trait Level: sealed::Sealed {
    /// The BLAKE3 derivation context a parent mints this level under. Depth
    /// is in the label, so a cluster and a host of one name are two
    /// identities; this is the one spelling of that path.
    const LABEL: &'static str;
}

/// A level that mints another. A terminal level holds no impl, which is the
/// whole of the fence.
pub trait Parent: Level {
    type Child: Level;
}

/// The root of trust: the 32 bytes an operator keeps.
pub enum Root {}
/// A cluster: the operator's identity in it, and the hosts it mints.
pub enum Cluster {}
/// A host: the identity a machine binds with and opens its secrets with.
pub enum Host {}

impl Level for Root {
    const LABEL: &'static str = "belmont identity v1 root";
}
impl Level for Cluster {
    const LABEL: &'static str = "belmont identity v1 cluster";
}
impl Level for Host {
    const LABEL: &'static str = "belmont identity v1 host";
}

impl Parent for Root {
    type Child = Cluster;
}
impl Parent for Cluster {
    type Child = Host;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Root {}
    impl Sealed for super::Cluster {}
    impl Sealed for super::Host {}
}

/// The derivation context of the one identity a seed holds.
const ENDPOINT: &str = "belmont identity v1 endpoint";

/// 32 secret bytes at one level of the hierarchy, zeroized on drop.
///
/// Not `Clone` — a seed moving is a move, so an accidental duplication of
/// secret material is a compile error — and not `Serialize`: the one encoding
/// is the credential's, which spells it out.
pub struct Seed<L: Level> {
    bytes: Zeroizing<[u8; 32]>,
    level: PhantomData<L>,
}

/// The level and nothing else: a seed never reaches a log line.
impl<L: Level> fmt::Debug for Seed<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Seed<{}>(..)", std::any::type_name::<L>())
    }
}

impl<L: Level> Seed<L> {
    fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        Seed {
            bytes,
            level: PhantomData,
        }
    }

    /// 32 bytes from the operating system — what mints a seed nothing
    /// derives.
    fn random() -> Self {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes).expect("the operating system's entropy source");
        Self::new(bytes)
    }

    /// The one identity this seed holds: the ed25519 key it speaks, seals to
    /// and opens with.
    pub fn endpoint_key(&self) -> SecretKey {
        SecretKey::from_bytes(&Zeroizing::new(blake3::derive_key(
            ENDPOINT,
            self.bytes.as_slice(),
        )))
    }

    /// The address the network dials and the lock records: the public half of
    /// [`Self::endpoint_key`]. Pure in the seed, so a cluster's topology is
    /// computed, never asked.
    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint_key().public()
    }
}

impl<L: Parent> Seed<L> {
    /// Mint the child named `name`. The context is the child level's label
    /// and the key material is this seed followed by the name — the seed is
    /// a fixed 32 bytes, so the two never run together.
    pub fn child(&self, name: &Name) -> Seed<L::Child> {
        let mut hasher = blake3::Hasher::new_derive_key(L::Child::LABEL);
        hasher.update(self.bytes.as_slice());
        hasher.update(name.as_str().as_bytes());
        Seed::new(Zeroizing::new(*hasher.finalize().as_bytes()))
    }
}

impl Seed<Root> {
    /// Load the root of trust from `path`: 64 hex characters. The location is
    /// the caller's to supply — the seed lives wherever its owner keeps it,
    /// never a path baked into the tool.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!(
                "no seed at {p}; every verb but check takes the 32-byte hex root of trust — \
                 generate it once:\n  \
                 (umask 077; head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n' > {p})",
                p = path.display()
            );
        }
        let text = Zeroizing::new(
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        );
        let bytes: [u8; 32] = hex::decode(text.trim())
            .with_context(|| {
                format!(
                    "{} is not hex; the seed is 64 hex characters — generate a new one",
                    path.display()
                )
            })?
            .try_into()
            .map_err(|b: Vec<u8>| {
                anyhow!(
                    "{} decodes to {} bytes; the seed is 32 — generate a new one",
                    path.display(),
                    b.len()
                )
            })?;
        Ok(Seed::new(Zeroizing::new(bytes)))
    }

    /// A fresh root of trust.
    pub fn generate() -> Self {
        Self::random()
    }
}

impl Seed<Cluster> {
    /// A cluster minted from nothing — an independent cluster, whose seed no
    /// root reaches. The same type as a minted one, and indistinguishable
    /// downstream.
    pub fn generate() -> Self {
        Self::random()
    }
}

impl Seed<Host> {
    /// The wire form: the credential carries these 32 bytes, and this is the
    /// one way back from them to a seed.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Seed::new(Zeroizing::new(bytes))
    }

    /// The bytes a credential is written from.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }
}

/// `id` as age seals to it. The sealing target is the endpoint id — the same
/// ed25519 key the mesh dials — carried in age's `ssh-ed25519` stanza, whose
/// conversion to X25519 is the age crate's own. The text between them is
/// OpenSSH's, rendered by `ssh-key` and parsed by age.
pub fn age_recipient(id: EndpointId) -> age::ssh::Recipient {
    PublicKey::from(Ed25519PublicKey(*id.as_bytes()))
        .to_openssh()
        .expect("an ed25519 public key renders as one authorized_keys line")
        .parse()
        .expect("age reads the line ssh-key writes")
}

/// `key` as age opens with it — the opening half of [`age_recipient`],
/// through the same OpenSSH rendering.
pub fn age_identity(key: &SecretKey) -> age::ssh::Identity {
    let pair = Ed25519Keypair {
        public: Ed25519PublicKey(*key.public().as_bytes()),
        private: Ed25519PrivateKey::from_bytes(&key.to_bytes()),
    };
    let openssh = PrivateKey::from(pair)
        .to_openssh(LineEnding::LF)
        .expect("an ed25519 keypair renders as one OpenSSH private key");
    age::ssh::Identity::from_buffer(openssh.as_bytes(), None)
        .expect("age reads the key ssh-key writes")
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::str::FromStr;

    use super::*;

    fn root() -> Seed<Root> {
        Seed::new(Zeroizing::new([7u8; 32]))
    }

    fn name(s: &str) -> Name {
        Name::from_str(s).unwrap()
    }

    fn cluster() -> Seed<Cluster> {
        root().child(&name("dev"))
    }

    fn host() -> Seed<Host> {
        cluster().child(&name("dev-3"))
    }

    /// The pinned scheme: `blake3::derive_key` under the level labels, the
    /// seed and the name as key material, and the one endpoint context above
    /// each seed. These vectors move only when the scheme is deliberately
    /// re-cut, which rotates every identity in every cluster.
    #[test]
    fn the_scheme_is_pinned() {
        assert_eq!(
            cluster().endpoint_id().to_string(),
            "46421e78ab5139cff429590c4e853beb0cf4b83cb039957775e590cdd31818c9"
        );
        assert_eq!(
            host().endpoint_id().to_string(),
            "8d996ab4bda52decacfc6d1b0f867a5ae7683d7c64368206c45add4659338298"
        );
    }

    /// Depth rides the label: one name at two levels is two identities,
    /// because the context differs.
    #[test]
    fn a_name_at_two_levels_is_two_identities() {
        let as_cluster = root().child(&name("dev"));
        let as_host = cluster().child(&name("dev"));
        assert_ne!(as_cluster.endpoint_id(), as_host.endpoint_id());
        assert_ne!(*as_cluster.bytes, *as_host.bytes);
    }

    /// A name scopes a seed, and a name under another parent is another seed.
    #[test]
    fn names_scope_their_seeds() {
        let other = root().child(&name("prod"));
        assert_ne!(cluster().endpoint_id(), other.endpoint_id());
        assert_ne!(
            host().endpoint_id(),
            cluster().child(&name("dev-4")).endpoint_id()
        );
        assert_ne!(
            host().endpoint_id(),
            other.child(&name("dev-3")).endpoint_id()
        );
    }

    /// The key is not the seed: a leaked endpoint key mints no children.
    #[test]
    fn the_key_is_not_the_seed() {
        assert_ne!(host().endpoint_key().to_bytes(), *host().as_bytes());
        assert_ne!(cluster().endpoint_id(), host().endpoint_id());
    }

    /// The one identity does both jobs: a file sealed to a citizen's endpoint
    /// id opens with that citizen's endpoint key, through age's own
    /// ssh-ed25519 conversion, and with no other.
    #[test]
    fn the_endpoint_key_seals_and_opens() {
        let seed = host();
        let recipient = age_recipient(seed.endpoint_id());
        let mut sealed = Vec::new();
        let mut writer =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .unwrap()
                .wrap_output(&mut sealed)
                .unwrap();
        writer.write_all(b"hunter2").unwrap();
        writer.finish().unwrap();

        let opened = |key: &SecretKey| -> Option<Vec<u8>> {
            let identity = age_identity(key);
            let mut plain = Vec::new();
            age::Decryptor::new(sealed.as_slice())
                .unwrap()
                .decrypt(std::iter::once(&identity as &dyn age::Identity))
                .ok()?
                .read_to_end(&mut plain)
                .unwrap();
            Some(plain)
        };
        assert_eq!(opened(&seed.endpoint_key()).unwrap(), b"hunter2");
        assert!(opened(&cluster().endpoint_key()).is_none());
    }

    /// Independence is the same type: a randomly minted cluster mints hosts
    /// the way a derived one does, and nothing downstream can tell.
    #[test]
    fn an_independent_cluster_mints_hosts_too() {
        let minted = Seed::<Cluster>::generate().child(&name("dev-3"));
        assert_ne!(minted.endpoint_id(), host().endpoint_id());
    }

    #[test]
    fn a_generated_root_is_its_own() {
        let generated = Seed::<Root>::generate();
        assert_ne!(
            generated.child(&name("dev")).endpoint_id(),
            cluster().endpoint_id()
        );
    }

    /// The wire form round-trips, and carries no more than the bytes.
    #[test]
    fn a_host_seed_survives_the_credential() {
        let seed = Seed::<Host>::from_bytes(*host().as_bytes());
        assert_eq!(seed.endpoint_id(), host().endpoint_id());
    }

    #[test]
    fn the_debug_of_a_seed_holds_no_bytes() {
        let text = format!("{:?}", host());
        assert!(
            text.starts_with("Seed<") && text.ends_with("Host>(..)"),
            "{text}"
        );
        assert!(!text.contains(&hex::encode(host().as_bytes())), "{text}");
    }

    #[test]
    fn a_seed_loads_from_hex_and_refuses_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed.key");
        std::fs::write(&path, format!("{}\n", "07".repeat(32))).unwrap();
        let loaded = Seed::<Root>::load(&path).unwrap();
        assert_eq!(
            loaded.child(&name("dev")).endpoint_id(),
            cluster().endpoint_id()
        );

        std::fs::write(&path, "not-hex").unwrap();
        assert!(Seed::<Root>::load(&path).is_err());
        assert!(Seed::<Root>::load(&dir.path().join("absent")).is_err());
    }
}
