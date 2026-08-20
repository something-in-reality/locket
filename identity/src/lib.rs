//! identity — the seed hierarchy: a root mints clusters, a cluster mints
//! hosts, and every seed holds one identity. Each level is a BLAKE3 key
//! derivation of its parent, so the operator mints from the root what a host mints
//! from its credential and the two always agree.
//!
//! One identity per citizen: the ed25519 endpoint key is the dial target, the
//! attribution key and the membership entry. Sealing is symmetric and never
//! published: [`Seed::secret_key`] is a second derivation off the same seed,
//! so only a parent-seed holder seals or opens.
//!
//! One mechanism, recursive: [`Level`] is sealed and carries the derivation
//! context a parent mints it under; [`Parent`] names a level's child.
//! [`Seed::child`] and [`Seed::endpoint_key`] are written once and every level
//! gets them. [`Host`] terminates the chain by holding no [`Parent`] impl —
//! the fence is the absence of a trait, not a bespoke method set. Adding a
//! level is a marker enum, a label and a `Child` line.
//!
//! # Examples
//!
//! A root mints a cluster, a cluster mints a host, and every seed answers with
//! the endpoint id the lock records:
//!
//! ```
//! use identity::{Cluster, Host, Name, Root, Seed};
//!
//! let root = Seed::<Root>::generate();
//! let cluster: Seed<Cluster> = root.child(&"dev".parse::<Name>()?);
//! let host: Seed<Host> = cluster.child(&"dev-3".parse()?);
//!
//! assert_ne!(cluster.endpoint_id(), host.endpoint_id());
//! # Ok::<(), anyhow::Error>(())
//! ```

mod name;

use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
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
    /// The level this one mints.
    type Child: Level;
}

/// The root of trust: the 32 bytes an operator keeps.
#[derive(Debug)]
pub enum Root {}
/// A cluster: the operator's identity in it, and the hosts it mints.
#[derive(Debug)]
pub enum Cluster {}
/// A host: the identity a machine binds with and opens its secrets with.
#[derive(Debug)]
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

/// The derivation context of the symmetric key a seed seals with, separate
/// from [`ENDPOINT`] so the two keys of one seed are independent.
const SECRET: &str = "belmont identity v1 secret";

/// 32 secret bytes at one level of the hierarchy, zeroized on drop.
///
/// Not `Clone` — a seed moving is a move, so an accidental duplication of
/// secret material is a compile error — and not `Serialize`: the one encoding
/// is the credential's, which spells it out.
pub struct Seed<L: Level> {
    bytes: Zeroizing<[u8; 32]>,
    level: PhantomData<L>,
}

/// Prints the level and nothing else: a seed never reaches a log line.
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

    /// Returns 32 bytes from the operating system — what mints a seed nothing
    /// derives.
    ///
    /// # Panics
    ///
    /// Panics when the operating system's entropy source is unavailable.
    fn random() -> Self {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes).expect("the operating system's entropy source");
        Self::new(bytes)
    }

    /// Returns the one identity this seed holds: the ed25519 key it speaks,
    /// seals to and opens with.
    pub fn endpoint_key(&self) -> SecretKey {
        SecretKey::from_bytes(&Zeroizing::new(blake3::derive_key(
            ENDPOINT,
            self.bytes.as_slice(),
        )))
    }

    /// Returns the address the network dials and the lock records: the public
    /// half of [`Self::endpoint_key`].
    ///
    /// Pure in the seed, so a cluster's topology is computed, never asked.
    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint_key().public()
    }

    /// Returns the symmetric key this seed seals with, domain-separated from
    /// the endpoint key by its own context label.
    ///
    /// Sealing has no public half, so a blob opens for the seed that sealed it
    /// and for its holders alone — a root seals an intake, a host's seed opens
    /// what was rewrapped to it.
    pub fn secret_key(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(blake3::derive_key(SECRET, self.bytes.as_slice()))
    }
}

impl<L: Parent> Seed<L> {
    /// Mints the child named `name`.
    ///
    /// The context is the child level's label and the key material is this
    /// seed followed by the name — the seed is a fixed 32 bytes, so the two
    /// never run together.
    #[must_use]
    pub fn child(&self, name: &Name) -> Seed<L::Child> {
        let mut hasher = blake3::Hasher::new_derive_key(L::Child::LABEL);
        hasher.update(self.bytes.as_slice());
        hasher.update(name.as_str().as_bytes());
        Seed::new(Zeroizing::new(*hasher.finalize().as_bytes()))
    }
}

impl Seed<Root> {
    /// Loads the root of trust from `path`: 64 hex characters.
    ///
    /// The location is the caller's to supply — the seed lives wherever its
    /// owner keeps it, never a path baked into the tool.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!("no seed at {}", path.display());
        }
        let text = Zeroizing::new(
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        );
        let bytes: [u8; 32] = hex::decode(text.trim())
            .with_context(|| format!("the seed at {} is 64 hex characters", path.display()))?
            .try_into()
            .map_err(|b: Vec<u8>| {
                anyhow!(
                    "expected a 32-byte seed at {}, found {} bytes",
                    path.display(),
                    b.len()
                )
            })?;
        Ok(Seed::new(Zeroizing::new(bytes)))
    }

    /// Returns a fresh root of trust.
    ///
    /// # Panics
    ///
    /// Panics when the operating system's entropy source is unavailable.
    #[must_use]
    pub fn generate() -> Self {
        Self::random()
    }
}

impl Seed<Cluster> {
    /// Returns a cluster minted from nothing — an independent cluster, whose
    /// seed no root reaches.
    ///
    /// The same type as a minted one, and indistinguishable downstream.
    ///
    /// # Panics
    ///
    /// Panics when the operating system's entropy source is unavailable.
    #[must_use]
    pub fn generate() -> Self {
        Self::random()
    }
}

impl Seed<Host> {
    /// Returns the seed the credential's 32 bytes name.
    ///
    /// The one way back from the wire form to a seed.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Seed::new(Zeroizing::new(bytes))
    }

    /// Returns the bytes a credential is written from.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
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
    /// seed and the name as key material, and the endpoint and secret
    /// contexts above each seed. These vectors move only when the scheme is
    /// deliberately re-cut, which rotates every identity and every seal in
    /// every cluster.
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
        assert_eq!(
            hex::encode(*root().secret_key()),
            "724ea918eeadc2896cbead5c7c6ab0ddf25086c3c5358096a1f95488f5225b12"
        );
        assert_eq!(
            hex::encode(*host().secret_key()),
            "b4c0db0f6ced5656531deab143fa4368c01c4ab3cdd0570441ae7f0b409e4755"
        );
    }

    /// The two keys of one seed are independent: the sealing key is neither
    /// the seed nor the endpoint key, and no other seed derives it.
    #[test]
    fn the_secret_key_is_the_seeds_alone() {
        let seed = host();
        assert_ne!(*seed.secret_key(), *seed.as_bytes());
        assert_ne!(
            seed.secret_key().as_slice(),
            &seed.endpoint_key().to_bytes()
        );
        assert_ne!(*seed.secret_key(), *cluster().secret_key());
        assert_ne!(
            *seed.secret_key(),
            *cluster().child(&name("dev-4")).secret_key()
        );
        assert_ne!(
            *seed.secret_key(),
            *root()
                .child(&name("prod"))
                .child(&name("dev-3"))
                .secret_key()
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
