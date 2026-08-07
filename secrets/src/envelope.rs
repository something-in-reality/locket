//! The envelope: XChaCha20-Poly1305 over a 32-byte key from
//! [`identity::Seed::secret_key`], with the nonce prepended to the
//! ciphertext. Sealing is symmetric, so a blob names neither its key nor its
//! audience — the lock says who a blob was sealed for, and the key says
//! whether it opens.

use anyhow::{Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit, OsRng};
use chacha20poly1305::{AeadCore, XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

/// The bytes an XChaCha20-Poly1305 nonce occupies, and the prefix every
/// sealed blob carries. 24 bytes leaves random generation safe for the
/// number of blobs one key ever seals.
const NONCE: usize = 24;

/// Seal `plaintext` under `key`: a fresh random nonce, then the ciphertext
/// and its tag.
pub fn seal(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .expect("XChaCha20-Poly1305 seals any plaintext that fits in memory");
    [nonce.as_slice(), &ciphertext].concat()
}

/// Open `sealed` under `key`. A blob sealed for another seed, a truncated
/// blob and a tampered blob are one refusal: the key does not open it.
pub fn open(key: &[u8; 32], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let plaintext = sealed
        .split_at_checked(NONCE)
        .and_then(|(nonce, ciphertext)| {
            XChaCha20Poly1305::new(key.into())
                .decrypt(XNonce::from_slice(nonce), ciphertext)
                .ok()
        })
        .context(
            "this blob does not open with this seed's key; a blob opens for the seed it was \
             sealed to, and a blob that was truncated or altered opens for none — re-author \
             the lock with the seed that seals this cluster, then re-run",
        )?;
    Ok(Zeroizing::new(plaintext))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use identity::{Name, Seed};

    use super::*;

    fn root() -> Seed<identity::Root> {
        Seed::<identity::Root>::generate()
    }

    fn name(text: &str) -> Name {
        Name::from_str(text).unwrap()
    }

    /// The round trip, and the whole of what a key decides: the seed that
    /// sealed a blob opens it, and every other seed is refused.
    #[test]
    fn a_blob_opens_for_the_seed_that_sealed_it() {
        let root = root();
        let host = root.child(&name("dev")).child(&name("dev-3"));
        let sealed = seal(&root.secret_key(), b"hunter2");
        assert_eq!(
            open(&root.secret_key(), &sealed).unwrap().as_slice(),
            b"hunter2"
        );
        assert!(open(&host.secret_key(), &sealed).is_err());
        assert!(open(&Seed::<identity::Root>::generate().secret_key(), &sealed).is_err());
    }

    /// The nonce is per-seal, so one key seals one plaintext to two blobs and
    /// both open.
    #[test]
    fn two_seals_of_one_plaintext_differ() {
        let key = root().secret_key();
        let (first, second) = (seal(&key, b"hunter2"), seal(&key, b"hunter2"));
        assert_ne!(first, second);
        assert_eq!(open(&key, &first).unwrap(), open(&key, &second).unwrap());
    }

    /// A blob is authenticated: a byte moved anywhere in it, and a blob too
    /// short to hold a nonce, are refusals and never a plaintext.
    #[test]
    fn a_tampered_blob_is_refused() {
        let key = root().secret_key();
        let sealed = seal(&key, b"hunter2");
        for index in [0, NONCE, sealed.len() - 1] {
            let mut tampered = sealed.clone();
            tampered[index] ^= 1;
            assert!(open(&key, &tampered).is_err(), "byte {index}");
        }
        assert!(open(&key, &sealed[..NONCE]).is_err());
        assert!(open(&key, &[]).is_err());
    }

    /// An empty plaintext seals and opens: a file with no bytes is a file.
    #[test]
    fn an_empty_plaintext_survives() {
        let key = root().secret_key();
        assert!(open(&key, &seal(&key, b"")).unwrap().is_empty());
    }
}
