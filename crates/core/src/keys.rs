use std::str::FromStr;

use bip39::{Language, Mnemonic};
use derive_more::Debug;
use zeroize::Zeroizing;

use crate::{HostName, Identity, LocketName, SecretKey};

type Bytes = Zeroizing<[u8; 32]>;

/// The secret from which the keys of lockets are derived.
///
/// It is written as a mnemonic of 24 English words ([BIP 39]).
///
/// [BIP 39]: https://github.com/bitcoin/bips/blob/master/bip-0039.mediawiki
#[derive(Debug)]
#[debug("RootKey(..)")]
pub struct RootKey(Bytes);

/// The secret of one locket, which signs [`Members`](crate::Members) and derives the host keys.
#[derive(Debug)]
#[debug("LocketKey(..)")]
pub struct LocketKey(Bytes);

/// The secret of one host, written as 64 hexadecimal digits.
#[derive(Debug)]
#[debug("HostKey(..)")]
pub struct HostKey(Bytes);

const LOCKET: &str = "locket 2026-12-04 locket seed";
const HOST: &str = "locket 2026-12-04 host seed";
const LOCKET_ED25519: &str = "locket 2026-12-04 locket endpoint key";
const HOST_ED25519: &str = "locket 2026-12-04 host endpoint key";
const AGE: &str = "locket 2026-12-25 age identity";

impl RootKey {
    /// Returns the 24 words of the key.
    ///
    /// # Panics
    ///
    /// Does not panic: 32 bytes are the entropy of 24 words.
    #[must_use]
    pub fn words(&self) -> Zeroizing<String> {
        let mnemonic = Mnemonic::from_entropy(self.0.as_slice());
        let mnemonic = Zeroizing::new(mnemonic.expect("32 bytes are the entropy of 24 words"));
        Zeroizing::new(mnemonic.to_string())
    }

    /// Derives the key of the locket `name`.
    #[must_use]
    pub fn locket(&self, name: &LocketName) -> LocketKey {
        LocketKey(derive(
            LOCKET,
            &[self.0.as_slice(), name.as_ref().as_bytes()],
        ))
    }
}

/// Parses 24 words.
impl FromStr for RootKey {
    type Err = bip39::Error;

    fn from_str(words: &str) -> Result<RootKey, bip39::Error> {
        let mnemonic = Mnemonic::parse_in_normalized(Language::English, words)?;
        let mnemonic = Zeroizing::new(mnemonic);
        let entropy = Zeroizing::new(mnemonic.to_entropy());
        let bytes = <[u8; 32]>::try_from(entropy.as_slice());
        let bytes = bytes.map_err(|_| bip39::Error::BadWordCount(mnemonic.word_count()))?;
        Ok(RootKey(Zeroizing::new(bytes)))
    }
}

impl LocketKey {
    // r[key.derived]
    /// Derives the key of the host `name`.
    #[must_use]
    pub fn host(&self, name: &HostName) -> HostKey {
        HostKey(derive(HOST, &[self.0.as_slice(), name.as_ref().as_bytes()]))
    }

    /// Derives the Ed25519 key, whose public key identifies the locket.
    #[must_use]
    pub fn secret_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(LOCKET_ED25519, &[self.0.as_slice()]))
    }
}

impl HostKey {
    /// Returns the 64 hexadecimal digits of the key.
    #[must_use]
    pub fn to_hex(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.0.as_slice()))
    }

    /// Derives the Ed25519 key, whose public key is the host's endpoint ID.
    #[must_use]
    pub fn secret_key(&self) -> SecretKey {
        SecretKey::from_bytes(&derive(HOST_ED25519, &[self.0.as_slice()]))
    }

    /// Derives the age identity, whose public half is the host's recipient.
    ///
    /// # Panics
    ///
    /// Does not panic: any 32 bytes are an identity.
    #[must_use]
    pub fn identity(&self) -> Identity {
        const PREFIX: bech32::Hrp = bech32::Hrp::parse_unchecked("AGE-SECRET-KEY-PQ-");
        let bytes = derive(AGE, &[HOST_ED25519.as_bytes(), self.0.as_slice()]);
        let text = bech32::encode_upper::<bech32::Bech32>(PREFIX, bytes.as_slice());
        let text = Zeroizing::new(text.expect("32 bytes fit into a Bech32 string"));
        text.parse().expect("any 32 bytes are an identity")
    }
}

/// Parses 64 hexadecimal digits.
impl FromStr for HostKey {
    type Err = hex::FromHexError;

    fn from_str(text: &str) -> Result<HostKey, hex::FromHexError> {
        let mut bytes = Bytes::default();
        hex::decode_to_slice(text, bytes.as_mut_slice())?;
        Ok(HostKey(bytes))
    }
}

/// Returns the BLAKE3 `derive_key` of the concatenated `material`.
fn derive(context: &str, material: &[&[u8]]) -> Bytes {
    let mut hasher = Zeroizing::new(blake3::Hasher::new_derive_key(context));
    for part in material {
        hasher.update(part);
    }
    Zeroizing::new(hasher.finalize().into())
}
