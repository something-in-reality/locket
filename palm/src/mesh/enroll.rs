//! The medium: what a host is born holding, stamped into its birth image's
//! kernel cmdline. Every field is derived from the lock at stamp time — the
//! seed never travels, and a newborn with no lock still knows where the
//! cluster is reachable.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::lock::{Lock, StorePath};
use crate::seed::identity::{self, EndpointId, Seed};

/// The cmdline word the blob rides on, base64 of [`Medium::encode`].
pub const CMDLINE_KEY: &str = "enroll.medium=";

/// The blob's first eight bytes — a medium is recognised before it is read.
const MAGIC: [u8; 8] = *b"012BIRTH";

/// The wire version. A reader refuses anything else: fields arrive as the
/// birth story grows, and a newborn must never guess at a shape it predates.
const VERSION: u16 = 2;

/// magic(8) || version(u16) || length(u32) || postcard(payload) || blake3(payload)(32)
const HEADER: usize = 8 + 2 + 4;
const DIGEST: usize = 32;

/// What a host is born holding. Nothing here is a secret except the identity
/// key, which is the host itself: one read of the seed would compromise every
/// host in the cluster, so the seed stays where it is and only the leaf
/// travels.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub struct Medium {
    pub cluster: String,
    pub host: String,
    /// The host's iroh secret — its identity. Zeroed on drop wherever palm
    /// holds it; the stamped image and the cmdline the newborn boots with hold
    /// it in the clear, so the image's permissions are its confidentiality.
    pub key: Zeroizing<[u8; 32]>,
    /// The closure this host starts life on. A newborn realises it and
    /// switches, so its first convergence needs nothing but its own store —
    /// the bytes ride the image's pool or arrive through the substituter face.
    pub closure: StorePath,
    /// Where the mesh homes: `"default"` (n0's public set) or the owned
    /// relay's url, verbatim from the lock.
    pub relay: Option<String>,
    /// The log host's endpoint — the newborn folds its first deploy off it.
    pub log: EndpointId,
    /// The object holders' endpoints — where the newborn reads closure #1's
    /// bytes from.
    pub holders: Vec<EndpointId>,
}

/// Every field but the key: an `assert_eq!` or a log line must not be the way
/// an identity escapes.
impl std::fmt::Debug for Medium {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Medium {
            cluster,
            host,
            key: _,
            closure,
            relay,
            log,
            holders,
        } = self;
        f.debug_struct("Medium")
            .field("cluster", cluster)
            .field("host", host)
            .field("closure", closure)
            .field("relay", relay)
            .field("log", log)
            .field("holders", holders)
            .finish_non_exhaustive()
    }
}

impl Medium {
    /// The medium `host` is born holding: the lock, the seed's derivation of
    /// that host's identity, and the closure palm built for it.
    pub fn of(seed: &Seed, lock: &Lock, host: &str, closure: &std::path::Path) -> Result<Self> {
        let cluster = &lock.cluster;
        let endpoint_of = |name: &str| -> Result<EndpointId> {
            Ok(lock
                .hosts
                .get(name)
                .with_context(|| format!("cluster `{cluster}` declares no host `{name}`"))?
                .endpoint)
        };
        // The lock's entry for `host` is what makes the name a host at all.
        endpoint_of(host)?;
        let log = lock.log_host().with_context(|| {
            format!("cluster `{cluster}` runs no log — a newborn would have nothing to converge on")
        })?;
        let holders = lock
            .object
            .as_ref()
            .map(|o| o.hosts.iter().map(|h| endpoint_of(h.as_str())).collect())
            .transpose()?
            .unwrap_or_default();
        Ok(Medium {
            cluster: cluster.clone(),
            host: host.to_string(),
            key: identity::iroh_secret(seed, cluster, host)?,
            closure: StorePath::try_from(closure.display().to_string())?,
            relay: lock.relay.clone(),
            log: endpoint_of(log.as_str())?,
            holders,
        })
    }

    /// The framed blob: postcard between a fixed header and the payload's
    /// blake3, so a truncated or corrupt cmdline is caught before a byte of it
    /// is believed. The hash is unkeyed — it proves the bytes arrived whole,
    /// not who wrote them; whoever can rewrite the region can rehash it.
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        let payload = Zeroizing::new(postcard::to_stdvec(self).context("encoding the medium")?);
        let mut blob = Zeroizing::new(Vec::with_capacity(HEADER + payload.len() + DIGEST));
        blob.extend_from_slice(&MAGIC);
        blob.extend_from_slice(&VERSION.to_le_bytes());
        blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        blob.extend_from_slice(&payload);
        blob.extend_from_slice(blake3::hash(&payload).as_bytes());
        Ok(blob)
    }

    pub fn decode(blob: &[u8]) -> Result<Self> {
        if blob.len() < HEADER + DIGEST {
            bail!("the medium is {} bytes — too short to be one", blob.len());
        }
        if blob[..8] != MAGIC {
            bail!("no medium here — the blob carries no 012 magic");
        }
        let version = u16::from_le_bytes([blob[8], blob[9]]);
        if version != VERSION {
            bail!("the medium is version {version}; this member reads version {VERSION}");
        }
        let length = u32::from_le_bytes([blob[10], blob[11], blob[12], blob[13]]) as usize;
        if blob.len() != HEADER + length + DIGEST {
            bail!(
                "the medium declares a {length}-byte payload but carries {}",
                blob.len().saturating_sub(HEADER + DIGEST)
            );
        }
        let payload = &blob[HEADER..HEADER + length];
        if blake3::hash(payload).as_bytes() != &blob[HEADER + length..] {
            bail!("the medium's hash does not match its payload");
        }
        postcard::from_bytes(payload).context("decoding the medium")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn medium() -> Medium {
        Medium {
            cluster: "dev".into(),
            host: "dev-3".into(),
            key: Zeroizing::new([7u8; 32]),
            closure: StorePath::try_from("/nix/store/aaaa-nixos-system-dev-3".to_string()).unwrap(),
            relay: Some("default".into()),
            log: iroh_base::SecretKey::from_bytes(&[1u8; 32]).public(),
            holders: vec![iroh_base::SecretKey::from_bytes(&[2u8; 32]).public()],
        }
    }

    #[test]
    fn a_medium_survives_the_wire() {
        let blob = medium().encode().unwrap();
        assert_eq!(Medium::decode(&blob).unwrap(), medium());
    }

    /// An `assert_eq!` or a `{:?}` must not be how the identity gets out.
    #[test]
    fn the_debug_of_a_medium_holds_no_key() {
        let text = format!("{:?}", medium());
        assert!(!text.contains("key"), "{text}");
        assert!(!text.contains(&format!("{:?}", [7u8; 32])), "{text}");
        assert!(text.contains("dev-3"), "{text}");
    }

    #[test]
    fn a_rewritten_payload_is_refused() {
        let mut blob = medium().encode().unwrap();
        let last = blob.len() - DIGEST - 1;
        blob[last] ^= 0xff;
        let err = Medium::decode(&blob).unwrap_err().to_string();
        assert!(err.contains("hash"), "{err}");
    }

    #[test]
    fn a_foreign_blob_is_refused() {
        let mut blob = medium().encode().unwrap();
        blob[0] = b'X';
        let err = Medium::decode(&blob).unwrap_err().to_string();
        assert!(err.contains("magic"), "{err}");

        let err = Medium::decode(b"012BIRTH").unwrap_err().to_string();
        assert!(err.contains("too short"), "{err}");
    }

    #[test]
    fn another_version_is_refused_rather_than_guessed_at() {
        let mut blob = medium().encode().unwrap();
        blob[8] = VERSION.to_le_bytes()[0] + 1;
        let err = Medium::decode(&blob).unwrap_err().to_string();
        assert!(err.contains("version"), "{err}");
    }
}
