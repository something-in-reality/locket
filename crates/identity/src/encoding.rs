//! The encoding of the crate's persisted formats: a postcard enum whose variant is the version,
//! with exactly one encoding per value. [`decode`] reads the version first, refuses one newer than
//! the format's latest, and accepts only the bytes [`encode`] writes for the decoded value.

use postcard::ser_flavors::Size;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// A persisted format: a postcard enum whose variant index is its version less one.
pub(crate) trait Format: Serialize + DeserializeOwned {
    /// The format as an error names it: `"a credential"`.
    const NAME: &'static str;
    /// The latest version, which is the number of variants.
    const LATEST: u32;
}

/// Returns the postcard encoding of `value`, written once into a buffer of its exact size.
///
/// A credential's encoding holds a seed, and the single allocation keeps it in one buffer, which
/// the caller zeroizes.
pub(crate) fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    let size = postcard::serialize_with_flavor(value, Size::default())
        .expect("postcard sizes the crate's persisted formats");
    let mut bytes = vec![0; size];
    postcard::to_slice(value, &mut bytes).expect("postcard writes a value into a buffer its size");
    bytes
}

/// Decodes `bytes` as the format `T`.
///
/// The re-encoding is compared in a zeroized buffer, since a credential's encoding holds a seed.
///
/// # Errors
///
/// [`Error::Version`] when the bytes declare a version past [`Format::LATEST`], and
/// [`Error::Decode`] when they fail to decode or differ from the encoding of the value they decode
/// to: trailing bytes and overlong varints.
pub(crate) fn decode<T: Format>(bytes: &[u8]) -> Result<T> {
    let refused = |source| Error::Decode {
        format: T::NAME,
        source,
    };
    let (index, _) = postcard::take_from_bytes::<u32>(bytes).map_err(refused)?;
    if index >= T::LATEST {
        return Err(Error::Version {
            format: T::NAME,
            found: index.saturating_add(1),
            latest: T::LATEST,
        });
    }
    let value = postcard::from_bytes(bytes).map_err(refused)?;
    if Zeroizing::new(encode(&value)).as_slice() == bytes {
        Ok(value)
    } else {
        Err(refused(postcard::Error::DeserializeBadEncoding))
    }
}
