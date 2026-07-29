//! The derivation family under `host_root`: every key a host holds is an
//! HKDF leaf of its root, so identity is stable by derivation — the daemon
//! derives its own keys from its credential, palm derives every host's
//! public halves from seed-derived roots, and the two always agree.

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use protocol::HostRoot;

pub use iroh_base::{EndpointId, SecretKey};

/// Domain-separation salt for every derivation in this scheme.
/// Changing it rotates every identity in every cluster.
const SALT: &[u8] = b"012/identity/v0";

fn derive(ikm: &[u8], info: &str) -> Zeroizing<[u8; 32]> {
    let mut okm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(SALT), ikm)
        .expand(info.as_bytes(), &mut *okm)
        .expect("one block is within hkdf-sha256 bounds");
    okm
}

/// The host's endpoint key, at `key/iroh` under its root — the ed25519
/// identity its mesh socket binds with.
pub fn endpoint_key(root: &HostRoot) -> SecretKey {
    SecretKey::from_bytes(&derive(root.as_bytes(), "key/iroh"))
}

/// The address the network dials: the public half of [`endpoint_key`].
/// Pure in the root, so topology is computed, never asked.
pub fn endpoint_id(root: &HostRoot) -> EndpointId {
    endpoint_key(root).public()
}

fn secret_scalar(root: &HostRoot) -> Zeroizing<[u8; 32]> {
    derive(root.as_bytes(), "key/secrets")
}

/// The host's age identity (`AGE-SECRET-KEY-…`), at `key/secrets` under its
/// root — opens the `.secret` files in its closure at activation. Bech32
/// text because age constructs an identity from nothing else.
pub fn secret_identity(root: &HostRoot) -> Zeroizing<String> {
    let scalar = secret_scalar(root);
    let hrp = bech32::Hrp::parse("age-secret-key-").expect("fixed hrp");
    let mut encoded = bech32::encode::<bech32::Bech32>(hrp, scalar.as_slice())
        .expect("32 bytes fit one bech32 string");
    encoded.make_ascii_uppercase();
    Zeroizing::new(encoded)
}

/// The broker's root credential material, at `key/log-root` under the log
/// host's root — what the host running the broker provisions it with, and
/// what the seed-holder re-derives to dial as root. `belmont_log::credential`
/// renders it; this is the derivation alone.
pub fn log_root_key(root: &HostRoot) -> Zeroizing<[u8; 32]> {
    derive(root.as_bytes(), "key/log-root")
}

/// A member's own broker credential material, at `key/log-member` under its
/// own root — what the member authenticates to the log with. The seed-holder
/// derives the identical value for every host, which is what lets it
/// provision members that never share a root with the broker.
pub fn log_member_key(root: &HostRoot) -> Zeroizing<[u8; 32]> {
    derive(root.as_bytes(), "key/log-member")
}

/// The host's nix signing key, at `key/nix-signing` under its root — the
/// ed25519 pair a builder signs the store paths it builds with. The daemon
/// derives it from its credential; palm derives the identical key from the
/// seed, so `palm build --with-closure` signs as the host's builder would.
/// The nix key-file rendering — name, base64, `nix store sign` — is the
/// builder crate's; this is the derivation alone.
pub fn nix_signing_key(root: &HostRoot) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&derive(root.as_bytes(), "key/nix-signing"))
}

/// The host's age recipient (`age1…`) — what its `.secret` files are sealed
/// to. The x25519 public half of [`secret_identity`], computed directly so
/// sealing never handles the secret side.
pub fn secret_recipient(root: &HostRoot) -> String {
    let scalar = secret_scalar(root);
    let secret = x25519_dalek::StaticSecret::from(*scalar);
    let public = x25519_dalek::PublicKey::from(&secret);
    let hrp = bech32::Hrp::parse("age").expect("fixed hrp");
    bech32::encode::<bech32::Bech32>(hrp, public.as_bytes())
        .expect("32 bytes fit one bech32 string")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> HostRoot {
        HostRoot::new([7u8; 32])
    }

    /// The pinned scheme: HKDF-SHA256, salt `012/identity/v0`, leaves
    /// `key/iroh` and `key/secrets` — byte-for-byte the derivation palm and
    /// the member already agreed on. These vectors move only when the scheme
    /// is deliberately re-cut, which rotates every identity in every cluster.
    #[test]
    fn the_scheme_is_pinned() {
        assert_eq!(
            endpoint_id(&root()).to_string(),
            "1507cbdb419dedfe77a65f34cdf80c6f9a2e324a6751aec8f538a5b6e9b8e849"
        );
        assert_eq!(
            secret_identity(&root()).as_str(),
            "AGE-SECRET-KEY-1X3DCPVKZKAAUGSKZLYFG49NXVYYM5903608RASX73A3QKK7850CS66W7JS"
        );
        assert_eq!(
            secret_recipient(&root()),
            "age16l99zqvusmz9kwnlh6h4ekr354fz8dt88u2yqeaxldd0v74mk3qsmu69ww"
        );
    }

    #[test]
    fn the_recipient_is_the_identity_public_half() {
        use std::str::FromStr;
        let identity = age::x25519::Identity::from_str(&secret_identity(&root())).unwrap();
        assert_eq!(identity.to_public().to_string(), secret_recipient(&root()));
    }

    #[test]
    fn roots_get_distinct_identities() {
        let other = HostRoot::new([8u8; 32]);
        assert_ne!(endpoint_id(&root()), endpoint_id(&other));
        assert_ne!(secret_recipient(&root()), secret_recipient(&other));
    }

    #[test]
    fn keys_differ_from_their_root() {
        assert_ne!(*root().as_bytes(), endpoint_key(&root()).to_bytes());
    }

    #[test]
    fn the_two_leaves_differ() {
        // One leaked key must not be the other: the wire identity and the
        // secret opener share a root, never bytes.
        assert_ne!(endpoint_key(&root()).to_bytes(), *secret_scalar(&root()));
    }

    /// The log's two leaves join the pinned family: the broker's root
    /// credential under the log host's root, a member's own under its own,
    /// and neither is any sibling's bytes. Moving these locks every member
    /// out of the log until the broker is re-provisioned.
    #[test]
    fn the_log_leaves_are_pinned_and_their_own() {
        assert_eq!(
            hex::encode(log_root_key(&root()).as_slice()),
            "e22ca190a7d034d45ec6fe7365dc5d617a603ce5516e9d55a35fc08b7f02a5af"
        );
        assert_eq!(
            hex::encode(log_member_key(&root()).as_slice()),
            "aec537250e6203f53c3c4023d5fead43b155d29d1d4aa37f62c9974f71a79605"
        );
        for leaf in [log_root_key(&root()), log_member_key(&root())] {
            assert_ne!(*leaf, endpoint_key(&root()).to_bytes());
            assert_ne!(*leaf, *secret_scalar(&root()));
        }
        assert_ne!(*log_root_key(&root()), *log_member_key(&root()));
        assert_ne!(
            *log_member_key(&root()),
            *log_member_key(&HostRoot::new([8u8; 32]))
        );
    }

    /// The signing leaf joins the pinned family: deterministic, distinct
    /// from its siblings, and moved only by a deliberate re-cut of the
    /// scheme — which invalidates every signature every member trusts.
    #[test]
    fn the_signing_leaf_is_pinned_and_its_own() {
        let key = nix_signing_key(&root());
        assert_eq!(
            hex::encode(key.verifying_key().as_bytes()),
            "9630db08090ddada401d782ccb4c6d219f4dd97d57c79a5a4b2d24658efe6ac5"
        );
        assert_ne!(*key.as_bytes(), endpoint_key(&root()).to_bytes());
        assert_ne!(*key.as_bytes(), *secret_scalar(&root()));
        assert_ne!(
            key.verifying_key().as_bytes(),
            nix_signing_key(&HostRoot::new([8u8; 32]))
                .verifying_key()
                .as_bytes()
        );
    }
}
