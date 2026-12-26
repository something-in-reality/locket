use std::marker::PhantomData;

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::{IfIsHumanReadable, serde_as};

use crate::{Event, Members, PublicKey, SecretKey, Signature};

/// A type whose JSON encoding can be signed.
pub trait Signable: Serialize + DeserializeOwned {
    /// The domain separator, which precedes the encoded value in the signed message.
    ///
    /// No domain separator is a prefix of another.
    const DOMAIN: &'static str;
}

impl Signable for Event {
    const DOMAIN: &'static str = "locket 2026-12-26 event";
}

impl Signable for Members {
    const DOMAIN: &'static str = "locket 2026-12-26 members";
}

/// An encoded value and its signature.
///
/// The signature covers a domain separator and the encoded bytes. Hosts store and forward these bytes
/// unchanged, so the encoding does not have to be canonical.
///
/// The value is encoded as JSON. The log and the streams encode the whole with postcard.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Signed<T> {
    #[serde_as(as = "IfIsHumanReadable<Base64>")]
    bytes: Bytes,
    signer: PublicKey,
    signature: Signature,
    #[serde(skip)]
    _type: PhantomData<T>,
}

/// A value whose signature is valid.
///
/// The caller decides whether the signer is authorized.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Verified<T> {
    /// The key that signed the value.
    pub signer: PublicKey,
    /// The value.
    pub value: T,
}

/// An error that is returned if a signed value cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum SignedError {
    /// The signature does not match the bytes and the signer.
    #[error("invalid signature")]
    Signature,
    /// The signed bytes do not encode a value of the type.
    #[error("invalid encoding")]
    Encoding(#[from] serde_json::Error),
}

impl<T: Signable> Signed<T> {
    /// Encodes `value` and signs it with `key`.
    ///
    /// # Errors
    ///
    /// Returns an error if `value` has no JSON encoding.
    pub fn sign(value: &T, key: &SecretKey) -> Result<Signed<T>, serde_json::Error> {
        let bytes = Bytes::from(serde_json::to_vec(value)?);
        Ok(Signed {
            signer: key.public(),
            signature: key.sign(&message::<T>(&bytes)),
            bytes,
            _type: PhantomData,
        })
    }

    /// Verifies the signature and returns the value with its signer.
    ///
    /// # Errors
    ///
    /// - [`SignedError::Signature`] if the signature is invalid.
    /// - [`SignedError::Encoding`] if the signed bytes do not encode a `T`.
    pub fn verify(&self) -> Result<Verified<T>, SignedError> {
        let (message, signer) = (message::<T>(&self.bytes), self.signer);
        let verified = signer.verify(&message, &self.signature);
        verified.map_err(|_| SignedError::Signature)?;
        let value = serde_json::from_slice(&self.bytes)?;
        Ok(Verified { signer, value })
    }
}

fn message<T: Signable>(bytes: &[u8]) -> Vec<u8> {
    [T::DOMAIN.as_bytes(), bytes].concat()
}
