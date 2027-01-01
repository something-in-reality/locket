use std::{cell::RefCell, collections::BTreeSet, io, marker::PhantomData, str::FromStr};

use bytes::Bytes;
use derive_more::{Debug, Display, From, Into};
use iroh_base::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};

use crate::{Key, Record};

/// The BLAKE3 digest of a blob.
///
/// A value that contains a digest references the blob. The log accepts the event only if it has the
/// blob, and keeps the blob while the event is current.
///
/// # Examples
///
/// ```
/// use locket_core::{Archive, Digest, Encoded};
///
/// let contents = Digest::from([7; 32]);
/// let archive = Encoded::new(&Archive { path: "/nix/store/example".into(), contents });
///
/// assert!(archive.blobs().contains(&contents));
/// ```
#[derive(
    Clone, Copy, Debug, Display, PartialEq, Eq, PartialOrd, Ord, Hash, From, Into, Deserialize,
)]
#[debug("{self}")]
#[display("{}", blake3::Hash::from(*_0))]
#[from([u8; 32], blake3::Hash)]
#[into([u8; 32])]
pub struct Digest([u8; 32]);

impl Digest {
    /// Checks that `contents` is the digest of what has been read of the blob `self`.
    ///
    /// # Errors
    ///
    /// Returns an error of the kind `InvalidData` if it is another one.
    pub fn verify(self, contents: impl Into<Self>) -> io::Result<()> {
        if self == contents.into() {
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::InvalidData, format!("the blob {self} is damaged")))
    }
}

impl FromStr for Digest {
    type Err = blake3::HexError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<blake3::Hash>().map(Self::from)
    }
}

thread_local! {
    /// The digests in the value that [`Encoded::new`] is encoding.
    static REFERENCED: RefCell<Option<BTreeSet<Digest>>> = const { RefCell::new(None) };
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        REFERENCED.with_borrow_mut(|referenced| referenced.as_mut().map(|it| it.insert(*self)));
        self.0.serialize(serializer)
    }
}

/// The name of contents that the log stores, as `blob` of `locket:log/blob`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    /// The digest of the contents.
    pub digest: Digest,
    /// The number of bytes.
    pub size: u64,
}

/// A value encoded with [postcard], and the blobs that it references.
///
/// [postcard]: https://postcard.jamesmunns.com
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Encoded {
    bytes: Bytes,
    blobs: BTreeSet<Digest>,
}

impl Encoded {
    /// Encodes `value`.
    ///
    /// # Panics
    ///
    /// Panics if the implementation of [`Serialize`] fails.
    #[must_use]
    pub fn new(value: &impl Serialize) -> Self {
        Self::try_new(value).expect("the value can be encoded")
    }

    /// Encodes `value`.
    ///
    /// # Errors
    ///
    /// Returns the error of the implementation of [`Serialize`].
    pub fn try_new(value: &impl Serialize) -> Result<Self, postcard::Error> {
        REFERENCED.set(Some(BTreeSet::new()));
        let bytes = postcard::to_stdvec(value);
        let blobs = REFERENCED.take().unwrap_or_default();
        Ok(Self { bytes: bytes?.into(), blobs })
    }

    /// Decodes the value.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Encoding`] if the bytes are not the encoding of a `T`.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, DecodeError> {
        Ok(postcard::from_bytes(&self.bytes)?)
    }

    /// Returns the encoding.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Returns the digests in the value.
    #[must_use]
    pub fn blobs(&self) -> &BTreeSet<Digest> {
        &self.blobs
    }
}

/// A value with an Ed25519 signature of its type and its encoding.
///
/// [`verify`](Signed::verify) is the only access to the value.
///
/// # Examples
///
/// ```
/// use locket_core::{Configuration, SecretKey, Signed};
///
/// # fn example(configuration: &Configuration) -> Result<(), locket_core::DecodeError> {
/// let locket = SecretKey::generate();
/// let signed = Signed::new(configuration, &locket);
///
/// let configuration = signed.verify(&locket.public())?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Signed<T> {
    value: Encoded,
    signature: Signature,
    #[debug(skip)]
    _type: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned> Signed<T>
where
    Self: Record,
{
    /// Encodes `value`, and signs it with `signer`.
    #[must_use]
    pub fn new(value: &T, signer: &SecretKey) -> Self {
        let value = Encoded::new(value);
        Self { signature: signer.sign(&Self::message(&value)), value, _type: PhantomData }
    }

    /// Returns the value if the holder of `signer` has signed it.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Signature`] if the signature is not one of `signer`, and
    /// [`DecodeError::Encoding`] if the signed bytes are not the encoding of a `T`.
    pub fn verify(&self, signer: &PublicKey) -> Result<T, DecodeError> {
        signer
            .verify(&Self::message(&self.value), &self.signature)
            .map_err(|_| DecodeError::Signature)?;
        self.value.decode()
    }

    fn message(value: &Encoded) -> Vec<u8> {
        [b"locket ", Self::TYPE.as_bytes(), b"\0", value.bytes()].concat()
    }
}

/// An error returned when an encoding is not that of the expected value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The event has another type.
    #[error("`{key}` is not a key of the type `{expected}`")]
    Type {
        /// The key of the event.
        key: Key,
        /// The type that was expected.
        expected: &'static str,
    },
    /// The bytes are not an encoding of the type.
    #[error("the value is not encoded as its type requires")]
    Encoding(#[from] postcard::Error),
    /// The value is not signed by the expected key.
    #[error("the value is not signed by the expected key")]
    Signature,
}
