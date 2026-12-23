use postcard::ser_flavors::Size;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Error, Result};

/// A stored value: the version, as postcard writes the index of a variant (1 is the byte 0), then
/// the value's postcard encoding. Each value has one encoding, and no other is read.
pub trait Format: Serialize + DeserializeOwned {
    const NAME: &'static str;

    /// The version that this build writes and reads.
    const VERSION: u32 = 1;

    /// Returns the encoding in one buffer of its size, so that no copy of a seed is left behind.
    fn encode(&self) -> Vec<u8> {
        let versioned = (Self::VERSION - 1, self);
        let size = postcard::serialize_with_flavor(&versioned, Size::default())
            .expect("postcard sizes a serde value");
        let mut bytes = vec![0; size];
        postcard::to_slice(&versioned, &mut bytes)
            .expect("postcard writes a value into a buffer its size");
        bytes
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let refused = |source| Error::Decode {
            format: Self::NAME,
            source,
        };
        let (index, value) = postcard::take_from_bytes::<u32>(bytes).map_err(refused)?;
        let found = index.saturating_add(1);
        if found != Self::VERSION {
            return Err(Error::Version {
                format: Self::NAME,
                found,
                expected: Self::VERSION,
            });
        }
        let value = postcard::from_bytes(value).map_err(refused)?;
        if Zeroizing::new(Format::encode(&value)).as_slice() == bytes {
            Ok(value)
        } else {
            Err(refused(postcard::Error::DeserializeBadEncoding))
        }
    }
}
