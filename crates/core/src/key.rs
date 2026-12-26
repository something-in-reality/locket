use std::{fmt, str::FromStr};

use aes_siv::{KeyInit, siv::Aes256Siv};
use data_encoding::{BASE64, HEXLOWER};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use iroh_base::{PublicKey, SecretKey};

/// Derives the key `name` from `parent`.
///
/// The key of a locket is derived from its root key, and the key of a host from the key of the
/// locket. The parent can't be computed from a derived key.
///
/// # Examples
///
/// ```
/// use locket_core::{SecretKey, derive_key};
///
/// let root = SecretKey::generate();
/// let locket = derive_key(&root, "locket");
/// let server = derive_key(&locket, "server");
///
/// assert_eq!(server.public(), derive_key(&locket, "server").public());
/// assert_ne!(server.public(), derive_key(&locket, "workstation").public());
/// ```
#[must_use]
pub fn derive_key(parent: &SecretKey, name: &str) -> SecretKey {
    let material = Zeroizing::new([&parent.to_bytes(), name.as_bytes()].concat());
    SecretKey::from_bytes(&blake3::derive_key("locket 2026-12-26 derived key", &material))
}

/// Returns the token that a relay of the locket `locket` expects. Every member can derive it.
#[must_use]
pub fn relay_token(locket: &PublicKey) -> String {
    HEXLOWER.encode(&blake3::derive_key("locket 2026-12-27 relay token", locket.as_bytes()))
}

/// A secret, encrypted with AES-SIV for the holder of a key.
///
/// The encryption is deterministic: the same secret and the same key have the same ciphertext. The
/// text form is Base64.
///
/// # Examples
///
/// ```
/// use locket_core::{Encrypted, SecretKey};
///
/// let reader = SecretKey::generate();
/// let secret = Encrypted::new(b"hunter2", &reader);
///
/// assert_eq!(*secret.decrypt(&reader)?, b"hunter2");
/// assert!(secret.decrypt(&SecretKey::generate()).is_err());
/// # Ok::<(), locket_core::DecryptError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Encrypted(Vec<u8>);

impl Encrypted {
    /// Encrypts `secret` for the holder of `reader`.
    ///
    /// # Panics
    ///
    /// Panics if `secret` is longer than AES-SIV permits, which is more than 2⁶⁰ bytes.
    #[must_use]
    pub fn new(secret: &[u8], reader: &SecretKey) -> Self {
        Self(cipher(reader).encrypt([[]; 0], secret).expect("the secret fits in memory"))
    }

    /// Decrypts the secret.
    ///
    /// # Errors
    ///
    /// Returns an error if the secret was encrypted for another key, or was changed.
    pub fn decrypt(&self, reader: &SecretKey) -> Result<Zeroizing<Vec<u8>>, DecryptError> {
        cipher(reader).decrypt([[]; 0], &self.0).map(Zeroizing::new).map_err(|_| DecryptError)
    }
}

fn cipher(reader: &SecretKey) -> Aes256Siv {
    let mut key = Zeroizing::new([0; 64]);
    blake3::Hasher::new_derive_key("locket 2026-12-26 AES-SIV")
        .update(&*Zeroizing::new(reader.to_bytes()))
        .finalize_xof()
        .fill(&mut *key);
    Aes256Siv::new((&*key).into())
}

impl fmt::Display for Encrypted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        BASE64.encode_display(&self.0).fmt(f)
    }
}

impl FromStr for Encrypted {
    type Err = DecryptError;

    fn from_str(text: &str) -> Result<Self, DecryptError> {
        BASE64.decode(text.trim_ascii().as_bytes()).map(Self).map_err(|_| DecryptError)
    }
}

/// An error returned when a secret can't be decrypted with a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the secret is not encrypted for this key")]
pub struct DecryptError;
