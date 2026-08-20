//! The envelope: XChaCha20-Poly1305 over a 32-byte key from
//! [`identity::Seed::secret_key`], with the nonce prepended to the
//! ciphertext. Sealing is symmetric, so a blob names neither its key nor its
//! audience — the lock says who a blob was sealed for, and the key says
//! whether it opens. The associated data is the secret's `src`, so a blob
//! authenticates its position in the tree as well as its bytes.

use anyhow::{Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

/// The bytes an XChaCha20-Poly1305 nonce occupies, and the prefix every
/// sealed blob carries.
const NONCE: usize = 24;

/// The derivation context of the synthetic nonce. The nonce is a PRF of the
/// key, the associated data and the plaintext, so identical inputs seal to
/// identical blobs and a repeated nonce carries a repeated message.
const CONTEXT: &str = "belmont secrets v1 nonce";

/// Returns the synthetic nonce: BLAKE3 under [`CONTEXT`] over the key, the
/// associated data and the plaintext, each length-prefixed so no pair of inputs
/// hashes alike by running one field into the next.
///
/// The first 24 bytes of the digest.
fn nonce(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> XNonce {
    let mut hasher = blake3::Hasher::new_derive_key(CONTEXT);
    for field in [key.as_slice(), aad, plaintext] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field);
    }
    *XNonce::from_slice(&hasher.finalize().as_bytes()[..NONCE])
}

/// Seals `plaintext` under `key`, authenticating `aad` alongside it: the
/// synthetic nonce, then the ciphertext and its tag.
///
/// Deterministic in its inputs, so a re-seal of the same secret is the same
/// blob and its content address holds still.
///
/// # Panics
///
/// Panics when the plaintext is longer than XChaCha20-Poly1305 seals, which is
/// past what fits in memory.
#[must_use]
pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = nonce(key, aad, plaintext);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("XChaCha20-Poly1305 seals any plaintext that fits in memory");
    [nonce.as_slice(), &ciphertext].concat()
}

/// Opens `sealed` under `key` and `aad`.
///
/// A blob sealed for another seed, one presented under the wrong source, a
/// truncated blob and a tampered blob are one refusal: the key does not open
/// it.
pub fn open(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let plaintext = sealed
        .split_at_checked(NONCE)
        .and_then(|(nonce, ciphertext)| {
            XChaCha20Poly1305::new(key.into())
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .ok()
        })
        .context(
            "this blob does not open with this seed's key; a blob opens for the seed and the \
             source it was sealed to, and a blob that was truncated, altered or presented under \
             another source opens for none",
        )?;
    Ok(Zeroizing::new(plaintext))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use identity::{Name, Seed};

    use super::*;

    const SRC: &[u8] = b"users/dyl/home/.config/git/credentials.secret";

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
        let sealed = seal(&root.secret_key(), SRC, b"hunter2");
        assert_eq!(
            open(&root.secret_key(), SRC, &sealed).unwrap().as_slice(),
            b"hunter2"
        );
        assert!(open(&host.secret_key(), SRC, &sealed).is_err());
        assert!(
            open(
                &Seed::<identity::Root>::generate().secret_key(),
                SRC,
                &sealed
            )
            .is_err()
        );
    }

    /// The nonce is a PRF of the inputs, so one key seals one plaintext under
    /// one source to one blob — determinism is the property, and a re-seal
    /// holds the blob's content address still.
    #[test]
    fn one_input_seals_to_one_blob() {
        let key = root().secret_key();
        let (first, second) = (seal(&key, SRC, b"hunter2"), seal(&key, SRC, b"hunter2"));
        assert_eq!(first, second);
        assert_eq!(
            open(&key, SRC, &first).unwrap(),
            open(&key, SRC, &second).unwrap()
        );
    }

    /// Every input moves the nonce: another plaintext, another key and
    /// another source each seal to another blob from the first byte.
    #[test]
    fn every_input_moves_the_nonce() {
        let key = root().secret_key();
        let sealed = seal(&key, SRC, b"hunter2");
        for other in [
            seal(&key, SRC, b"hunter3"),
            seal(&root().secret_key(), SRC, b"hunter2"),
            seal(
                &key,
                b"settings/tuning/root/var/lib/secrets/token.secret",
                b"hunter2",
            ),
        ] {
            assert_ne!(sealed, other);
            assert_ne!(sealed[..NONCE], other[..NONCE]);
        }
    }

    /// A blob authenticates its position: presented under another source, the
    /// key does not open it.
    #[test]
    fn a_blob_under_the_wrong_source_is_refused() {
        let key = root().secret_key();
        let sealed = seal(&key, SRC, b"hunter2");
        assert!(open(&key, b"settings/tuning/root/etc/issue", &sealed).is_err());
    }

    /// A blob is authenticated: a byte moved anywhere in it, and a blob too
    /// short to hold a nonce, are refusals and never a plaintext.
    #[test]
    fn a_tampered_blob_is_refused() {
        let key = root().secret_key();
        let sealed = seal(&key, SRC, b"hunter2");
        for index in [0, NONCE, sealed.len() - 1] {
            let mut tampered = sealed.clone();
            tampered[index] ^= 1;
            assert!(open(&key, SRC, &tampered).is_err(), "byte {index}");
        }
        assert!(open(&key, SRC, &sealed[..NONCE]).is_err());
        assert!(open(&key, SRC, &[]).is_err());
    }

    /// An empty plaintext seals and opens: a file with no bytes is a file.
    #[test]
    fn an_empty_plaintext_survives() {
        let key = root().secret_key();
        assert!(open(&key, SRC, &seal(&key, SRC, b"")).unwrap().is_empty());
    }
}
