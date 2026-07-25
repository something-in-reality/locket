//! Identity derivation: one seed → per-host roots → per-protocol keys.
//! Derivation is deterministic; hosts receive ready key files at deploy and
//! perform no cryptography themselves.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// A host's public identity on the network — iroh's endpoint id, the public
/// half of its derived key. Re-exported so the lock and the resolver speak
/// identity's vocabulary directly, without a separate iroh dependency.
pub use iroh_base::EndpointId;

/// Domain-separation salt for every derivation in this scheme.
/// Changing it rotates every identity in every cluster.
const SALT: &[u8] = b"012/identity/v0";

// Key material zeroes on drop, here and for every derivation below — freed
// memory carries nothing an attacker could dump.
pub struct Seed(Zeroizing<[u8; 32]>);

impl Seed {
    /// Fixture constructor for tests; production seeds come from `load`.
    #[doc(hidden)]
    pub fn test_only(bytes: [u8; 32]) -> Self {
        Seed(Zeroizing::new(bytes))
    }

    /// Loads the root of trust from `path`: 64 hex characters, file mode 0600.
    /// The location is the caller's to supply — the seed lives wherever the
    /// seed-holder keeps it, never a path baked into the tool.
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| {
            format!(
                "no seed at {p} — mint the root of trust once:\n  \
                 (umask 077; head -c 32 /dev/urandom | od -An -tx1 \
                 | tr -d ' \\n' > {p})",
                p = path.display()
            )
        })?;
        let bytes: [u8; 32] = hex::decode(text.trim())
            .with_context(|| format!("{} is not valid hex", path.display()))?
            .try_into()
            .map_err(|b: Vec<u8>| anyhow!("{} is {} bytes, want 32", path.display(), b.len()))?;
        Ok(Seed(Zeroizing::new(bytes)))
    }
}

fn derive(ikm: &[u8], info: &str) -> Result<Zeroizing<[u8; 32]>> {
    let mut okm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(SALT), ikm)
        .expand(info.as_bytes(), &mut *okm)
        .map_err(|e| anyhow!("hkdf expand for `{info}`: {e}"))?;
    Ok(okm)
}

/// The host's identity root: the single node all of its protocol keys derive
/// from. Salted with the cluster — a host name is scoped to its cluster, so
/// two clusters under one seed never share an identity.
pub fn host_root(seed: &Seed, cluster: &str, host: &str) -> Result<Zeroizing<[u8; 32]>> {
    derive(seed.0.as_slice(), &format!("cluster/{cluster}/host/{host}"))
}

/// The secret root: `.secret` files are encrypted at rest to a recipient
/// derived from here, so the seed-holder — and only it — opens them to reseal
/// per host. Seed-scoped, not cluster-scoped: features (and their sealed
/// secrets) are shared across clusters; client separation is a separate seed.
pub fn secret_root(seed: &Seed) -> Result<Zeroizing<[u8; 32]>> {
    derive(seed.0.as_slice(), "secret")
}

/// The host's iroh key, derived at path `key/iroh` under its root. The public half is the
/// EndpointId — the address the network dials.
pub fn iroh_key(root: &[u8; 32]) -> Result<iroh_base::SecretKey> {
    let key = derive(root, "key/iroh")?;
    Ok(iroh_base::SecretKey::from_bytes(&key))
}

/// The host's endpoint id: the public half of its derived iroh key, the
/// address the network dials. Pure in `(seed, cluster, host)`, so the lock
/// carries it as a derived fact — never a committed file.
pub fn node_id(seed: &Seed, cluster: &str, host: &str) -> Result<EndpointId> {
    let root = host_root(seed, cluster, host)?;
    Ok(iroh_key(&root)?.public())
}

/// The delivered key file body (`/var/lib/012-member/iroh.key`): the host's iroh
/// secret as 64 hex characters. Enroll writes it; the member daemon reads it.
pub fn key_file(seed: &Seed, cluster: &str, host: &str) -> Result<Zeroizing<String>> {
    let root = host_root(seed, cluster, host)?;
    let key = iroh_key(&root)?;
    Ok(Zeroizing::new(format!("{}\n", hex::encode(key.to_bytes()))))
}

/// The enrol session's iroh key, at `key/enroll` under the host's root —
/// stable across sessions, so an installer still dialing a killed session's
/// endpoint id reaches the re-run. Stability is safe: the id was always
/// public (it rides the medium in the clear); only the token gates
/// enrolment. A distinct leaf from `key/iroh`, so the session's id is never
/// the identity it delivers.
pub fn enroll_key(seed: &Seed, cluster: &str, host: &str) -> Result<iroh_base::SecretKey> {
    let root = host_root(seed, cluster, host)?;
    let key = derive(root.as_slice(), "key/enroll")?;
    Ok(iroh_base::SecretKey::from_bytes(&key))
}

/// A cluster role's key material — the cache's secrets, the operator's
/// provider-registration key. Role keys belong to the cluster, not to any
/// host, so they survive the role moving hosts.
pub fn role_key(seed: &Seed, cluster: &str, role: &str) -> Result<Zeroizing<[u8; 32]>> {
    derive(seed.0.as_slice(), &format!("cluster/{cluster}/role/{role}"))
}

/// The log credential: the broker's root password as a derived leaf, hex so
/// it survives any transport. The broker reads it from its env file; every
/// member reads it from `/var/lib/secrets/log.token` — one leaf, both sides.
pub fn log_token(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    let key = role_key(seed, cluster, "log/root")?;
    Ok(Zeroizing::new(format!("{}\n", hex::encode(key.as_slice()))))
}

/// The broker username the operator authenticates as: a read-only reader the
/// push ceremony provisions, distinct from the broker root every host uses.
pub const OPERATOR_LOG_USER: &str = "operator";

/// The operator's log credential: the seed-derived password `palm status`
/// re-derives each invocation and presents as the [`OPERATOR_LOG_USER`] reader.
/// A cluster role like `operator/ssh` — the leaf belongs to the cluster, not
/// any host — and never leaves the seed-holder's memory: derived in hand,
/// presented to the broker, stored nowhere.
pub fn operator_log_token(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    let key = role_key(seed, cluster, "operator/log")?;
    Ok(Zeroizing::new(format!("{}\n", hex::encode(key.as_slice()))))
}

/// The operator's public ssh key, OpenSSH-encoded — what cloud providers
/// require registered to create a machine. The private half is never
/// materialised by anyone: the key exists to satisfy the API and opens
/// nothing.
pub fn operator_key(seed: &Seed, cluster: &str) -> Result<String> {
    use base64::Engine;
    let scalar = role_key(seed, cluster, "operator/ssh")?;
    let public = ed25519_dalek::SigningKey::from_bytes(&scalar)
        .verifying_key()
        .to_bytes();
    // RFC 4253 wire format: two length-prefixed strings, the algorithm name
    // and the raw public key.
    let mut wire = Vec::new();
    for field in [b"ssh-ed25519".as_slice(), &public] {
        wire.extend_from_slice(&(field.len() as u32).to_be_bytes());
        wire.extend_from_slice(field);
    }
    Ok(format!(
        "ssh-ed25519 {} 012-operator",
        base64::engine::general_purpose::STANDARD.encode(wire)
    ))
}

fn secrets_scalar(root: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    derive(root, "key/secrets")
}

fn age_recipient(scalar: &[u8; 32]) -> Result<String> {
    use std::str::FromStr;
    let identity = age::x25519::Identity::from_str(&age_identity(scalar)?)
        .map_err(|e| anyhow!("age identity: {e}"))?;
    Ok(identity.to_public().to_string())
}

// Hand-encoded because age exposes no scalar constructor: an Identity parses
// only from its bech32 text, so the derived scalar must become that text here.
fn age_identity(scalar: &[u8; 32]) -> Result<Zeroizing<String>> {
    let hrp = bech32::Hrp::parse("age-secret-key-").map_err(|e| anyhow!("hrp: {e}"))?;
    let encoded = bech32::encode::<bech32::Bech32>(hrp, scalar)
        .map_err(|e| anyhow!("encoding identity: {e}"))?;
    Ok(Zeroizing::new(encoded.to_uppercase()))
}

/// The cluster secret recipient: `.secret` files are encrypted at rest to it,
/// so plaintext exists only in the seed-holder's memory at delivery.
pub fn secret_recipient(seed: &Seed) -> Result<String> {
    let root = secret_root(seed)?;
    let scalar = secrets_scalar(&root)?;
    age_recipient(&scalar)
}

/// A host's own secret recipient: palm reseals changed secrets to it, so
/// ciphertext bound for one host opens on exactly that host.
pub fn host_secret_recipient(seed: &Seed, cluster: &str, host: &str) -> Result<String> {
    let root = host_root(seed, cluster, host)?;
    let scalar = secrets_scalar(&root)?;
    age_recipient(&scalar)
}

/// The delivered opener (`/var/lib/secrets/identity.age`): the host's age
/// identity, derived like every key it holds — rotation re-derives, delivery
/// replaces, nothing is generated on the host.
pub fn host_secret_identity(seed: &Seed, cluster: &str, host: &str) -> Result<Zeroizing<String>> {
    let root = host_root(seed, cluster, host)?;
    let scalar = secrets_scalar(&root)?;
    let id = age_identity(&scalar)?;
    Ok(Zeroizing::new(format!("{}\n", id.as_str())))
}

/// The delivery signing key: palm signs every pushed secret bundle with it,
/// and hosts verify against [`deliver_key`] from their rendered config — the
/// lock distributes the trust, the seed holds the pen.
pub fn deliver_signing(seed: &Seed, cluster: &str) -> Result<ed25519_dalek::SigningKey> {
    let scalar = role_key(seed, cluster, "deliver")?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&scalar))
}

/// The closure signing secret (`/var/lib/secrets/nix-signing.key`), in nix's
/// secret-key-file format — the builder signs every store path it builds;
/// the signature travels with the artifact.
pub fn nix_signing_secret(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    use base64::Engine;
    let key = nix_signing(seed, cluster)?;
    Ok(Zeroizing::new(format!(
        "{cluster}:{}\n",
        base64::engine::general_purpose::STANDARD.encode(key.to_keypair_bytes())
    )))
}

/// The closure signing public key (`<cluster>:…`) — a derived lock fact every
/// member holds in its trusted keys. Named by cluster, so a host holding
/// membership in two clusters trusts two distinct keys.
pub fn nix_signing_key(seed: &Seed, cluster: &str) -> Result<String> {
    use base64::Engine;
    Ok(format!(
        "{cluster}:{}",
        base64::engine::general_purpose::STANDARD
            .encode(nix_signing(seed, cluster)?.verifying_key().to_bytes())
    ))
}

fn nix_signing(seed: &Seed, cluster: &str) -> Result<ed25519_dalek::SigningKey> {
    let scalar = role_key(seed, cluster, "nix-signing")?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&scalar))
}

/// The delivery verifying key, hex — a derived lock fact every host renders
/// into its daemon's config.
pub fn deliver_key(seed: &Seed, cluster: &str) -> Result<String> {
    Ok(hex::encode(
        deliver_signing(seed, cluster)?.verifying_key().to_bytes(),
    ))
}

/// The cluster secret identity — the seed-holder opens `.secret` files with it
/// to reseal per host. Never written to disk.
pub fn secret_identity(seed: &Seed) -> Result<Zeroizing<String>> {
    let root = secret_root(seed)?;
    let scalar = secrets_scalar(&root)?;
    age_identity(&scalar)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Seed {
        Seed::test_only([7u8; 32])
    }

    #[test]
    fn derivation_is_deterministic() {
        let a = node_id(&seed(), "dev", "host-a").unwrap();
        let b = node_id(&seed(), "dev", "host-a").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn hosts_get_distinct_identities() {
        let a = node_id(&seed(), "dev", "host-a").unwrap();
        let b = node_id(&seed(), "dev", "vm").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn clusters_get_distinct_identities() {
        let a = node_id(&seed(), "dev", "server").unwrap();
        let b = node_id(&seed(), "prod", "server").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn signing_keys_are_cluster_scoped_and_consistent() {
        use base64::Engine;
        let b64 = &base64::engine::general_purpose::STANDARD;
        assert_ne!(
            nix_signing_key(&seed(), "dev").unwrap(),
            nix_signing_key(&seed(), "prod").unwrap()
        );
        // The secret file's keypair tail is the published public half, or the
        // builder would sign with a key nobody trusts.
        let secret = nix_signing_secret(&seed(), "dev").unwrap();
        let keypair = b64
            .decode(secret.trim().strip_prefix("dev:").unwrap())
            .unwrap();
        let public = nix_signing_key(&seed(), "dev").unwrap();
        assert_eq!(
            keypair[32..],
            b64.decode(public.strip_prefix("dev:").unwrap()).unwrap()
        );
    }

    #[test]
    fn secret_is_no_host() {
        let secret = secret_root(&seed()).unwrap();
        for host in ["secret", "host-a"] {
            assert_ne!(*secret, *host_root(&seed(), "dev", host).unwrap());
        }
    }

    #[test]
    fn keys_differ_from_roots() {
        let root = host_root(&seed(), "dev", "host-a").unwrap();
        let key = iroh_key(&root).unwrap();
        assert_ne!(*root, key.to_bytes());
    }

    #[test]
    fn the_operator_reader_is_not_the_broker_root() {
        // Least privilege by construction: the operator's cached credential
        // must never equal the root password every host carries.
        let root = log_token(&seed(), "dev").unwrap();
        let operator = operator_log_token(&seed(), "dev").unwrap();
        assert_ne!(*root, *operator);
        // …and it is deterministic, so a later ceremony re-derives the same leaf.
        assert_eq!(*operator, *operator_log_token(&seed(), "dev").unwrap());
    }

    #[test]
    fn the_enroll_session_is_stable_and_not_the_host() {
        let a = enroll_key(&seed(), "dev", "host-a").unwrap();
        let b = enroll_key(&seed(), "dev", "host-a").unwrap();
        assert_eq!(a.to_bytes(), b.to_bytes());
        // The session delivers the host's identity; it must never hold it.
        assert_ne!(a.public(), node_id(&seed(), "dev", "host-a").unwrap());
    }

    #[test]
    fn key_file_encodes_the_secret() {
        let text = key_file(&seed(), "dev", "host-a").unwrap();
        let bytes: [u8; 32] = hex::decode(text.trim()).unwrap().try_into().unwrap();
        let key = iroh_key(&host_root(&seed(), "dev", "host-a").unwrap()).unwrap();
        assert_eq!(bytes, key.to_bytes());
    }
}
