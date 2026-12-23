use std::fmt;

use aes_siv::KeyInit;
use aes_siv::siv::Aes256Siv;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::encoding::Format;
use crate::error::{Error, Result};

/// Bytes sealed under a seed.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Sealed(Vec<u8>);

impl Format for Sealed {
    const NAME: &'static str = "sealed bytes";
}

impl Sealed {
    pub(crate) fn seal(key: &[u8; 64], aad: &[&[u8]], plaintext: &[u8]) -> Self {
        let ciphertext = Aes256Siv::new(key.into())
            .encrypt(aad, plaintext)
            .expect("RFC 5297's S2V takes at most 126 associated data parts");
        Sealed(ciphertext)
    }

    pub(crate) fn open(&self, key: &[u8; 64], aad: &[&[u8]]) -> Result<Zeroizing<Vec<u8>>> {
        let Sealed(ciphertext) = self;
        let mut plaintext = Zeroizing::new(ciphertext.clone());
        Aes256Siv::new(key.into())
            .decrypt_in_place(aad, &mut *plaintext)
            .map_err(|_| Error::Open)?;
        Ok(plaintext)
    }
}

impl Serialize for Sealed {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&STANDARD.encode(self.encode()))
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for Sealed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if !deserializer.is_human_readable() {
            return Vec::deserialize(deserializer).map(Sealed);
        }
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        let bytes = STANDARD
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)?;
        Sealed::decode(&bytes).map_err(serde::de::Error::custom)
    }
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Sealed(ciphertext) = self;
        f.debug_struct("Sealed")
            .field("len", &ciphertext.len())
            .finish_non_exhaustive()
    }
}
