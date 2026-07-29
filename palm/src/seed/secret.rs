//! Secrets at rest: a `.secret` is sealed to the cluster recipient, and the
//! seed-holder is the one party that opens it.

use std::io::{Read, Write};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};
use zeroize::Zeroizing;

use crate::seed::identity::{self, Seed};

/// Seal plaintext to the seed's secret recipient — the bytes a `.secret`
/// file holds at rest. Bytes in, bytes out: no trimming, no framing.
pub fn seal(seed: &Seed, plain: &[u8]) -> Result<Vec<u8>> {
    seal_to(&identity::secret_recipient(seed)?, plain)
}

fn seal_to(recipient: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let recipient =
        age::x25519::Recipient::from_str(recipient).map_err(|e| anyhow!("recipient: {e}"))?;
    let mut sealed = Vec::new();
    let mut w = age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
        .map_err(|e| anyhow!("age encryptor: {e}"))?
        .wrap_output(&mut sealed)
        .map_err(|e| anyhow!("age wrap: {e}"))?;
    w.write_all(plain).context("sealing plaintext")?;
    w.finish().context("finishing seal")?;
    Ok(sealed)
}

/// Open a sealed `.secret` with the seed — the inverse of [`seal`].
pub fn open(seed: &Seed, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let identity = age::x25519::Identity::from_str(&identity::secret_identity(seed)?)
        .map_err(|e| anyhow!("cluster secret identity: {e}"))?;
    decrypt(sealed, &identity)
}

fn decrypt(sealed: &[u8], identity: &age::x25519::Identity) -> Result<Zeroizing<Vec<u8>>> {
    let mut plain = Zeroizing::new(Vec::new());
    age::Decryptor::new(sealed)
        .map_err(|e| anyhow!("reading age header: {e}"))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("decrypting: {e}"))?
        .read_to_end(&mut plain)
        .context("reading decrypted stream")?;
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_opens_what_seal_sealed() {
        let seed = Seed::test_only([7u8; 32]);
        let sealed = seal(&seed, b"dop_v1_secret").expect("seal");

        let id = age::x25519::Identity::from_str(&identity::secret_identity(&seed).unwrap())
            .expect("identity");
        assert_eq!(decrypt(&sealed, &id).unwrap().as_slice(), b"dop_v1_secret");
    }
}
