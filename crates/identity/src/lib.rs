//! Identity derivation: one seed → per-host roots → per-protocol keys.
//!
//! All derivation happens here, on the operator's machine. Hosts receive
//! ready protocol key files at deploy and perform no identity cryptography.
//! Derivation is deterministic: the same seed and host name always yield
//! the same keys, so the operator carries no key database.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use hkdf::Hkdf;
use sha2::Sha256;

/// Domain-separation salt for every derivation in this scheme.
/// Changing it rotates every identity in every cluster.
const SALT: &[u8] = b"012/identity/v0";

pub struct Seed([u8; 32]);

/// The operator's home directory. The seed, derived key material, and the
/// operator's SSH key all hang off it; resolving `HOME` lives here so every
/// caller fails the same way when it is unset.
pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context("HOME is unset")?,
    ))
}

impl Seed {
    /// The seed lives in the operator's config dir, outside every repo.
    pub fn path() -> Result<PathBuf> {
        Ok(home()?.join(".config/012/seed"))
    }

    /// Fixture constructor for tests; production seeds come from `load`.
    #[doc(hidden)]
    pub fn test_only(bytes: [u8; 32]) -> Self {
        Seed(bytes)
    }

    /// Loads the root of trust: 64 hex characters, file mode 0600.
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        let text = fs::read_to_string(&path).with_context(|| {
            format!(
                "no seed at {} — mint the root of trust once:\n  \
                 mkdir -p ~/.config/012 && (umask 077; head -c 32 /dev/urandom \
                 | od -An -tx1 | tr -d ' \\n' > ~/.config/012/seed)",
                path.display()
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

/// The operator's identity root: the CLI dials the mesh with a key derived
/// here, so the relay and authorization can recognize the operator the same
/// way they recognize hosts. The info string sits outside the `host/`
/// namespace, so no host name can collide with it.
pub fn operator_root(seed: &Seed) -> Result<[u8; 32]> {
    derive(&seed.0, "operator")
}

/// The host's iroh key, derived at path `key/iroh` under its root. The public half is the
/// EndpointId — the address the mesh dials.
pub fn iroh_key(root: &[u8; 32]) -> Result<iroh_base::SecretKey> {
    Ok(iroh_base::SecretKey::from_bytes(&derive(root, "key/iroh")?))
}

/// The committed public identity (`hosts/<h>/id.pub`): the iroh public key.
pub fn id_pub(seed: &Seed, host: &str) -> Result<String> {
    let key = iroh_key(&host_root(seed, host)?)?;
    Ok(format!("{}\n", key.public()))
}

/// The operator's public identity (`operator.pub`): the role's iroh key,
/// committed so the relay's door recognizes the dialing CLI.
pub fn operator_id_pub(seed: &Seed) -> Result<String> {
    let key = iroh_key(&operator_root(seed)?)?;
    Ok(format!("{}\n", key.public()))
}

/// The delivered key file body (`/var/lib/palm/iroh.key`): the host's iroh
/// secret as 64 hex characters. Deploy writes it; hostd reads it.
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

/// The age recipient (`age1…`) secrets are sealed to for this host.
pub fn secrets_recipient(seed: &Seed, host: &str) -> Result<String> {
    age_recipient(secrets_scalar(&host_root(seed, host)?)?)
}

/// The delivered identity file body (`/var/lib/hostd/secrets.key`): the
/// host's age identity. Deploy writes it; activation decrypts with it.
pub fn secrets_identity_file(seed: &Seed, host: &str) -> Result<String> {
    Ok(age_identity(secrets_scalar(&host_root(seed, host)?)?)? + "\n")
}

/// The operator's age recipient: repo `.secret` files are sealed to it,
/// so plaintext exists only in operator memory at deploy.
pub fn operator_secrets_recipient(seed: &Seed) -> Result<String> {
    age_recipient(secrets_scalar(&operator_root(seed)?)?)
}

/// The operator's age identity — deploy opens repo `.secret` files with
/// it to reseal per host. Never written to disk.
pub fn operator_secrets_identity(seed: &Seed) -> Result<String> {
    age_identity(secrets_scalar(&operator_root(seed)?)?)
}

/// Name under which the fleet's store signatures travel.
pub const NIX_KEY_NAME: &str = "012-nix-1";

/// The fleet's store-signing keypair, derived at `key/nix` under the
/// operator's root: `(secret, public)` in nix's key file format. The
/// operator signs what it builds; members trust the public half.
pub fn nix_cache_key(seed: &Seed) -> Result<(String, String)> {
    let raw = derive(&operator_root(seed)?, "key/nix")?;
    let public = iroh_base::SecretKey::from_bytes(&raw).public();
    let mut expanded = [0u8; 64];
    expanded[..32].copy_from_slice(&raw);
    expanded[32..].copy_from_slice(public.as_bytes());
    Ok((
        format!(
            "{NIX_KEY_NAME}:{}\n",
            data_encoding::BASE64.encode(&expanded)
        ),
        format!(
            "{NIX_KEY_NAME}:{}\n",
            data_encoding::BASE64.encode(public.as_bytes())
        ),
    ))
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
        let a = id_pub(&seed(), "dev-vm").unwrap();
        let b = id_pub(&seed(), "dev-vm").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn hosts_get_distinct_identities() {
        let a = id_pub(&seed(), "dev-vm").unwrap();
        let b = id_pub(&seed(), "vm").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn operator_is_no_host() {
        let operator = operator_root(&seed()).unwrap();
        for host in ["operator", "dev-vm"] {
            assert_ne!(operator, host_root(&seed(), host).unwrap());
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
