//! The seed: the root of trust, and the derivations palm performs with it.
//! Every host key is a leaf of `host_root(cluster, host)` — the same family
//! the daemon derives from its credential (`mesh::identity`), so the two
//! always agree. Cluster-scoped material hangs off role leaves.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use hkdf::Hkdf;
use protocol::HostRoot;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Domain-separation salt for every derivation in this scheme.
/// Changing it rotates every identity in every cluster.
const SALT: &[u8] = b"belmont/identity/v0";

// Key material zeroes on drop, here and below — freed memory carries
// nothing an attacker could dump.
pub struct Seed(Zeroizing<[u8; 32]>);

impl Seed {
    /// Fixture constructor for tests; production seeds come from `load`.
    #[doc(hidden)]
    pub fn test_only(bytes: [u8; 32]) -> Self {
        Seed(Zeroizing::new(bytes))
    }

    /// Loads the root of trust from `path`: 64 hex characters. The location
    /// is the caller's to supply — the seed lives wherever the seed-holder
    /// keeps it, never a path baked into the tool.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!(
                "no seed at {p}; every verb but check takes the 32-byte hex root of trust — \
                 mint it once:\n  \
                 (umask 077; head -c 32 /dev/urandom | od -An -tx1 \
                 | tr -d ' \\n' > {p})",
                p = path.display()
            );
        }
        let text = Zeroizing::new(
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        );
        let bytes: [u8; 32] = hex::decode(text.trim())
            .with_context(|| {
                format!(
                    "{} is not hex; the seed is 64 hex characters — mint a new one",
                    path.display()
                )
            })?
            .try_into()
            .map_err(|b: Vec<u8>| {
                anyhow!(
                    "{} decodes to {} bytes; the seed is 32 — mint a new one",
                    path.display(),
                    b.len()
                )
            })?;
        Ok(Seed(Zeroizing::new(bytes)))
    }
}

fn derive(ikm: &[u8], info: &str) -> Zeroizing<[u8; 32]> {
    let mut okm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(SALT), ikm)
        .expand(info.as_bytes(), &mut *okm)
        .expect("one block is within hkdf-sha256 bounds");
    okm
}

/// A host's identity root — what its credential carries, and the node every
/// key it holds derives from (`mesh::identity`). Salted with the cluster: a
/// host name is scoped to its cluster, so two clusters under one seed never
/// share an identity.
pub fn host_root(seed: &Seed, cluster: &str, host: &str) -> HostRoot {
    HostRoot::new(*derive(
        seed.0.as_slice(),
        &format!("cluster/{cluster}/host/{host}"),
    ))
}

/// The repo-scope secret root: `.secret` files are sealed to its recipient
/// beside the placed hosts', so the seed-holder can always open and reseal
/// them. Seed-scoped, not cluster-scoped — features and their sealed
/// secrets are shared across clusters; client separation is a separate seed.
pub fn secret_root(seed: &Seed) -> HostRoot {
    HostRoot::new(*derive(seed.0.as_slice(), "secret"))
}

/// A cluster role's key material — state that belongs to the cluster, not
/// to any host, so it survives the role moving hosts.
fn role_key(seed: &Seed, cluster: &str, role: &str) -> Zeroizing<[u8; 32]> {
    derive(seed.0.as_slice(), &format!("cluster/{cluster}/role/{role}"))
}

/// The operator's per-invocation endpoint identity: palm is not a host — it
/// has no closure and publishes no facts about itself — but its dial still
/// authenticates as a derived leaf rather than an anonymous socket.
pub fn operator_endpoint_key(seed: &Seed, cluster: &str) -> iroh_base::SecretKey {
    iroh_base::SecretKey::from_bytes(&role_key(seed, cluster, "operator/endpoint"))
}

/// What every host trusts to realise a closure: the builder hosts' public
/// signing halves, in nix's `trusted-public-keys` form. The seed reaches
/// every host's root, so this is the one place the whole set exists;
/// composition renders it into each host and into the builder's config, and
/// it is stored nowhere else. A builder derives its own half from its own
/// credential under the same `host_root` and finds it here, which is what
/// holds the two derivations to the same bytes.
pub fn trusted_keys(seed: &Seed, lock: &protocol::Lock) -> Vec<String> {
    lock.builder_hosts()
        .iter()
        .map(|host| {
            builder::sign::public_key(&host_root(seed, &lock.cluster, host), &lock.cluster, host)
        })
        .collect()
}

/// Where the cluster's services are, derived: each service host's endpoint
/// id under its root. `release` publishes this in `Build`; `palm build`
/// renders the same values into a genesis closure — same derivation, two
/// consumers, no copy at rest.
pub fn topology(seed: &Seed, lock: &protocol::Lock) -> protocol::Topology {
    let ids = |hosts: &[String]| -> Vec<mesh::identity::EndpointId> {
        hosts
            .iter()
            .map(|host| mesh::identity::endpoint_id(&host_root(seed, &lock.cluster, host)))
            .collect()
    };
    protocol::Topology::of(&ids(lock.log_hosts()), &ids(lock.object_hosts()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Seed {
        Seed::test_only([7u8; 32])
    }

    /// The derivation family is pinned by `mesh::identity`'s vectors; this
    /// holds palm's side of the joint — root construction — to the same
    /// scheme: deterministic, and distinct per (cluster, host).
    #[test]
    fn roots_are_deterministic_and_scoped() {
        let a = host_root(&seed(), "dev", "dev-3");
        assert_eq!(a.as_bytes(), host_root(&seed(), "dev", "dev-3").as_bytes());
        assert_ne!(
            a.as_bytes(),
            host_root(&seed(), "dev", "local-server").as_bytes()
        );
        assert_ne!(a.as_bytes(), host_root(&seed(), "prod", "dev-3").as_bytes());
        assert_ne!(a.as_bytes(), secret_root(&seed()).as_bytes());
    }

    /// The compatibility joint: palm's root feeds `mesh::identity`, and the
    /// endpoint that falls out is the one the daemon derives from the same
    /// root in its credential.
    #[test]
    fn the_root_meets_the_mesh_family() {
        let root = host_root(&seed(), "dev", "dev-3");
        let id = mesh::identity::endpoint_id(&root);
        assert_eq!(id, mesh::identity::endpoint_key(&root).public());
    }

    /// The trust channel's joint: what palm renders into every host is
    /// exactly what the builder derives from its own credential, and a
    /// cluster naming no builder renders no trust at all.
    #[test]
    fn the_trusted_key_is_the_builders_own() {
        let mut lock = protocol::Lock::parse(FIXTURE).expect("the fixture lock");
        let keys = trusted_keys(&seed(), &lock);
        let credential = host_root(&seed(), &lock.cluster, "metal");
        assert_eq!(
            keys,
            [builder::sign::public_key(
                &credential,
                &lock.cluster,
                "metal"
            )]
        );

        lock.services.builder = None;
        assert!(trusted_keys(&seed(), &lock).is_empty());
    }

    /// The lock the compose gate interprets, so this derivation is held
    /// against the same artifact both expressions of the interface read.
    const FIXTURE: &str = include_str!("../tests/fixtures/compose/clusters/fixture/cluster.lock");

    #[test]
    fn cluster_roles_are_leaves_of_their_cluster() {
        assert_ne!(
            operator_endpoint_key(&seed(), "dev").public(),
            operator_endpoint_key(&seed(), "prod").public()
        );
    }

    #[test]
    fn a_seed_loads_from_hex_and_refuses_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed.key");
        std::fs::write(&path, format!("{}\n", "07".repeat(32))).unwrap();
        let loaded = Seed::load(&path).unwrap();
        assert_eq!(
            host_root(&loaded, "dev", "a").as_bytes(),
            host_root(&seed(), "dev", "a").as_bytes()
        );

        std::fs::write(&path, "not-hex").unwrap();
        assert!(Seed::load(&path).is_err());
        assert!(Seed::load(&dir.path().join("absent")).is_err());
    }
}
