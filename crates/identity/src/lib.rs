//! Identity derivation: one seed → per-host roots → per-protocol keys.
//!
//! All derivation happens here, on the machine that runs deploy. Hosts receive
//! ready protocol key files at deploy and perform no identity cryptography.
//! Derivation is deterministic: the same seed and host name always yield
//! the same keys, so deploy carries no key database.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use hkdf::Hkdf;
use sha2::Sha256;

/// A host's public identity on the network — iroh's endpoint id, the public
/// half of its derived key. Re-exported so the lock and the resolver speak
/// identity's vocabulary directly, without a separate iroh dependency.
pub use iroh_base::EndpointId;

/// Domain-separation salt for every derivation in this scheme.
/// Changing it rotates every identity in every cluster.
const SALT: &[u8] = b"012/identity/v0";

pub struct Seed([u8; 32]);

/// The home directory. The seed and derived key material hang off it;
/// resolving `HOME` lives here so every caller fails the same way when it is
/// unset.
pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context("HOME is unset")?,
    ))
}

impl Seed {
    /// Fixture constructor for tests; production seeds come from `load`.
    #[doc(hidden)]
    pub fn test_only(bytes: [u8; 32]) -> Self {
        Seed(bytes)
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
        let bytes = hex_decode(text.trim())
            .with_context(|| format!("{} is not 64 hex characters", path.display()))?;
        Ok(Seed(bytes))
    }
}

/// One derivation step: HKDF-SHA256(salt, ikm) expanded under `info`.
fn derive(ikm: &[u8], info: &str) -> Result<[u8; 32]> {
    let mut okm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(SALT), ikm)
        .expand(info.as_bytes(), &mut okm)
        .map_err(|e| anyhow!("hkdf expand for `{info}`: {e}"))?;
    Ok(okm)
}

/// The host's identity root: the single node all of its protocol keys derive from.
pub fn host_root(seed: &Seed, host: &str) -> Result<[u8; 32]> {
    derive(&seed.0, &format!("host/{host}"))
}

/// The cluster secret root: `.secret` files are encrypted at rest to a
/// recipient derived from here, so the seed-holder — and only it — opens them
/// to reseal per host. Its label sits outside the `host/` namespace, so no
/// host name can collide with it.
pub fn secret_root(seed: &Seed) -> Result<[u8; 32]> {
    derive(&seed.0, "secret")
}

/// The host's iroh key, derived at path `key/iroh` under its root. The public half is the
/// EndpointId — the address the network dials.
pub fn iroh_key(root: &[u8; 32]) -> Result<iroh_base::SecretKey> {
    Ok(iroh_base::SecretKey::from_bytes(&derive(root, "key/iroh")?))
}

/// The host's endpoint id: the public half of its derived iroh key, the
/// address the network dials. Pure in `(seed, host)`, so the lock carries it
/// as a derived fact — never a committed file.
pub fn node_id(seed: &Seed, host: &str) -> Result<EndpointId> {
    Ok(iroh_key(&host_root(seed, host)?)?.public())
}

/// The delivered key file body (`/var/lib/irohd/iroh.key`): the host's iroh
/// secret as 64 hex characters. Deploy writes it; irohd reads it.
pub fn key_file(seed: &Seed, host: &str) -> Result<String> {
    use std::fmt::Write;
    let key = iroh_key(&host_root(seed, host)?)?;
    let mut text = String::with_capacity(65);
    for byte in key.to_bytes() {
        write!(text, "{byte:02x}").context("encoding key file")?;
    }
    text.push('\n');
    Ok(text)
}

/// A secrets scalar, derived at `key/secrets` under a root — an X25519
/// key in age's encoding. Minted now: the protocol (sealed foreign
/// secrets) has landed.
fn secrets_scalar(root: &[u8; 32]) -> Result<[u8; 32]> {
    derive(root, "key/secrets")
}

fn age_recipient(scalar: [u8; 32]) -> Result<String> {
    let secret = x25519_dalek::StaticSecret::from(scalar);
    let public = x25519_dalek::PublicKey::from(&secret);
    let hrp = bech32::Hrp::parse("age").map_err(|e| anyhow!("hrp: {e}"))?;
    bech32::encode::<bech32::Bech32>(hrp, public.as_bytes())
        .map_err(|e| anyhow!("encoding recipient: {e}"))
}

fn age_identity(scalar: [u8; 32]) -> Result<String> {
    let hrp = bech32::Hrp::parse("age-secret-key-").map_err(|e| anyhow!("hrp: {e}"))?;
    let encoded = bech32::encode::<bech32::Bech32>(hrp, &scalar)
        .map_err(|e| anyhow!("encoding identity: {e}"))?;
    Ok(encoded.to_uppercase())
}

/// The cluster secret recipient: `.secret` files are encrypted at rest to it,
/// so plaintext exists only in the seed-holder's memory at deploy.
pub fn secret_recipient(seed: &Seed) -> Result<String> {
    age_recipient(secrets_scalar(&secret_root(seed)?)?)
}

/// The cluster secret identity — the seed-holder opens `.secret` files with it
/// to reseal per host. Never written to disk.
pub fn secret_identity(seed: &Seed) -> Result<String> {
    age_identity(secrets_scalar(&secret_root(seed)?)?)
}

fn hex_decode(s: &str) -> Result<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("expected 64 hex characters, got {} bytes", s.len());
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        let hi = (chunk[0] as char).to_digit(16).context("hex digit")?;
        let lo = (chunk[1] as char).to_digit(16).context("hex digit")?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> Seed {
        Seed([7u8; 32])
    }

    #[test]
    fn derivation_is_deterministic() {
        let a = node_id(&seed(), "dev-vm").unwrap();
        let b = node_id(&seed(), "dev-vm").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn hosts_get_distinct_identities() {
        let a = node_id(&seed(), "dev-vm").unwrap();
        let b = node_id(&seed(), "vm").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn secret_is_no_host() {
        let secret = secret_root(&seed()).unwrap();
        for host in ["secret", "dev-vm"] {
            assert_ne!(secret, host_root(&seed(), host).unwrap());
        }
    }

    #[test]
    fn keys_differ_from_roots() {
        let root = host_root(&seed(), "dev-vm").unwrap();
        let key = iroh_key(&root).unwrap();
        assert_ne!(root, key.to_bytes());
    }

    #[test]
    fn key_file_encodes_the_secret() {
        let text = key_file(&seed(), "dev-vm").unwrap();
        let bytes = hex_decode(text.trim()).unwrap();
        let key = iroh_key(&host_root(&seed(), "dev-vm").unwrap()).unwrap();
        assert_eq!(bytes, key.to_bytes());
    }
}
