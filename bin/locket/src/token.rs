//! `locket token`: a token of a bucket's subject, signed with the host's key of the bucket, which
//! the bucket's provider admits ([`provision::google_cloud::federation`]).

use std::path::Path;

use anyhow::Context as _;
use p256::pkcs8::DecodePrivateKey as _;
use provision::google_cloud::federation;

/// Prints the token of `subject` for `audience`, signed now with the P-256 key at `key`, a
/// PKCS#8 PEM private key as a unit reads its `p256` secret.
pub(crate) fn run(key: &Path, subject: &str, audience: &str) -> anyhow::Result<()> {
    let pem = fs_err::read_to_string(key)?;
    let secret = p256::SecretKey::from_pkcs8_pem(&pem)
        .with_context(|| format!("failed to read signing key `{}`", key.display()))?;
    let signing = p256::ecdsa::SigningKey::from(secret);
    let token = federation::token(&signing, subject, audience, jiff::Timestamp::now());
    println!("{token}");
    Ok(())
}
