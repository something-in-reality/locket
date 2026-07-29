//! Signing: the derived key in nix's own clothes. The pair derives from
//! `host_root` (`mesh::identity::nix_signing_key`); this module renders it
//! as the key files nix defines and signs through `nix store sign` — nix
//! computes each path's fingerprint (nar hash, size, references) from its
//! own database, so no second copy of that grammar exists here to drift.
//! The cost is the secret transiting a 0600 tempfile for the length of one
//! invocation, which is strictly less exposure than the on-disk
//! `secret-key-files` nix itself expects builders to keep.

use std::io::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use protocol::HostRoot;
use zeroize::Zeroizing;

use crate::proc;

/// The key's name, as it prefixes every signature and every trusted key:
/// scoped like the identity it derives from, so two clusters under one seed
/// never share a signer.
pub fn key_name(cluster: &str, host: &str) -> String {
    format!("belmont-{cluster}-{host}")
}

/// The secret key file's content — `<name>:base64(seed ‖ public)`, the
/// libsodium layout `nix key generate-secret` writes and `--key-file`
/// reads.
pub fn secret_key(root: &HostRoot, cluster: &str, host: &str) -> Zeroizing<String> {
    let key = mesh::identity::nix_signing_key(root);
    let mut bytes = Zeroizing::new([0u8; 64]);
    bytes[..32].copy_from_slice(key.as_bytes());
    bytes[32..].copy_from_slice(key.verifying_key().as_bytes());
    // Capacity reserved up front — 64 bytes encode to 88 base64 chars — so
    // the buffer never reallocates while it holds secret material; a realloc
    // would free the partial copy unzeroized.
    let name = key_name(cluster, host);
    let mut rendered = Zeroizing::new(String::with_capacity(name.len() + 1 + 88));
    rendered.push_str(&name);
    rendered.push(':');
    BASE64.encode_string(bytes.as_slice(), &mut rendered);
    rendered
}

/// The public half in trusted-public-keys form — `<name>:base64(public)`.
/// Composition renders it into every member's trusted keys, from the same
/// derivation this module signs under: the duty computes it from its own
/// credential and palm from the seed, so a member trusts exactly one key
/// and no key is ever stored.
pub fn public_key(root: &HostRoot, cluster: &str, host: &str) -> String {
    let key = mesh::identity::nix_signing_key(root);
    format!(
        "{}:{}",
        key_name(cluster, host),
        BASE64.encode(key.verifying_key().as_bytes())
    )
}

/// Sign `toplevel` and its whole closure in the local store, as the host's
/// derived key. The signatures land in the nix database, where ingest's
/// `nix path-info` reads them out into the CLOSURE facts.
pub fn closure(root: &HostRoot, cluster: &str, host: &str, toplevel: &Path) -> Result<()> {
    let secret = secret_key(root, cluster, host);
    // 0600 by tempfile's own default; dropped — removed — the moment the
    // sign returns.
    let mut file = tempfile::NamedTempFile::new().context("tempfile for the signing key")?;
    file.write_all(secret.as_bytes())
        .context("writing the signing key")?;
    proc::run(
        Command::new("nix")
            .args(["store", "sign", "--recursive", "--key-file"])
            .arg(file.path())
            .arg(toplevel),
        "nix store sign",
    )
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

    use super::*;

    fn root() -> HostRoot {
        HostRoot::new([7u8; 32])
    }

    fn decode(rendered: &str) -> (String, Vec<u8>) {
        let (name, body) = rendered.split_once(':').expect("name:base64");
        (name.to_string(), BASE64.decode(body).expect("base64"))
    }

    /// The round-trip the narinfo trust chain rests on: a signature made
    /// with the rendered secret file's key verifies under the rendered
    /// public form — the two files carry one pair.
    #[test]
    fn a_signature_under_the_secret_verifies_under_the_public() {
        let (secret_name, secret) = decode(&secret_key(&root(), "dev", "dev-3"));
        let (public_name, public) = decode(&public_key(&root(), "dev", "dev-3"));
        assert_eq!(secret_name, "belmont-dev-dev-3");
        assert_eq!(secret_name, public_name);
        assert_eq!(secret.len(), 64, "libsodium layout: seed then public");
        assert_eq!(
            secret[32..],
            public[..],
            "the secret file embeds the public half"
        );

        let key = SigningKey::from_bytes(&secret[..32].try_into().unwrap());
        let fingerprint = b"1;/nix/store/x-y;sha256-z;1;x-y";
        let signature: Signature = key.sign(fingerprint);
        VerifyingKey::from_bytes(&public.try_into().unwrap())
            .unwrap()
            .verify(fingerprint, &signature)
            .expect("the public form verifies what the secret form signed");
    }

    /// One signer per (cluster, host), stable across derivations — palm and
    /// the daemon agree from their two roots the way every other key does.
    #[test]
    fn signers_are_scoped_and_deterministic() {
        let a = public_key(&root(), "dev", "dev-3");
        assert_eq!(a, public_key(&root(), "dev", "dev-3"));
        assert_ne!(a, public_key(&root(), "dev", "local-server"));
        assert_ne!(a, public_key(&root(), "prod", "dev-3"));
    }
}
