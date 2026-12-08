//! `locket:blob/store`: content by hash, as streams.
//!
//! Every kernel holds a store of blobs and serves this interface to the components whose world
//! imports `locket:blob/store@1.0.0`. Content is added and read as a stream, verified against its
//! hash as it moves. A store host keeps each blob the log names; any other host keeps what it
//! added or read for a day.
//!
//! Natively, the functions are served by what a test registers with wit-bindgen's import
//! resolver, and panic where nothing is.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
pub use wit_bindgen::{StreamReader, StreamResult, StreamWriter};

use crate::runtime::bindings::locket::blob::store;
use crate::runtime::bindings::wit_stream;
use crate::{Error, Result};

/// The BLAKE3 hash of a blob's content.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    /// Returns the hash of `content`.
    pub fn of(content: &[u8]) -> Hash {
        Hash(*blake3::hash(content).as_bytes())
    }
}

impl fmt::Display for Hash {
    /// Writes the hash as 64 hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({self})")
    }
}

impl FromStr for Hash {
    type Err = Error;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash> {
        let invalid = || Error::Reject(format!("invalid hash `{s}`"));
        if s.len() != 64 || !s.is_ascii() {
            return Err(invalid());
        }
        let mut hash = [0; 32];
        for (byte, digits) in hash.iter_mut().zip(s.as_bytes().chunks(2)) {
            let digits = std::str::from_utf8(digits).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(digits, 16).map_err(|_| invalid())?;
        }
        Ok(Hash(hash))
    }
}

/// A blob: content named by its hash, with its size and media type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Blob {
    /// The BLAKE3 hash of the content.
    pub hash: Hash,
    /// The content's length in bytes.
    pub size: u64,
    /// The content's media type (RFC 6838): `application/wasm`.
    pub media_type: String,
}

/// Returns a stream and the writer that feeds it: content for [`add`], written as it is made.
pub fn stream() -> (StreamWriter<u8>, StreamReader<u8>) {
    wit_stream::new()
}

/// Adds the content `content` streams to this host's store, and returns its blob.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the store cannot hold it now.
pub async fn add(media_type: &str, content: StreamReader<u8>) -> Result<Blob> {
    blob(store::add(content, media_type.into()).await?)
}

/// Adds `content` to this host's store, and returns its blob.
///
/// # Errors
///
/// As [`add`].
pub async fn add_bytes(media_type: &str, content: Vec<u8>) -> Result<Blob> {
    let (mut writer, reader) = stream();
    let write = async move {
        writer.write_all(content).await;
    };
    let (added, ()) = futures::join!(add(media_type, reader), write);
    added
}

/// Returns a stream of the content of the blob named by `hash`, fetched from a store host where
/// this host does not hold it.
///
/// # Errors
///
/// Returns [`Error::Reject`] where no store host holds the blob.
pub async fn read(hash: &Hash) -> Result<StreamReader<u8>> {
    Ok(store::read(hash.0.to_vec()).await?)
}

/// Returns the content of the blob named by `hash`, as [`read`] streams it, verified against the
/// hash.
///
/// # Errors
///
/// As [`read`], and [`Error::Retry`] where the content streamed is not the blob's.
pub async fn read_bytes(hash: &Hash) -> Result<Vec<u8>> {
    let content = read(hash).await?.collect().await;
    if Hash::of(&content) != *hash {
        return Err(Error::Retry(format!("content read is not blob {hash}")));
    }
    Ok(content)
}

/// Makes this host's store hold the blob named by `hash`, fetching it from the store of the
/// host `host`.
///
/// # Errors
///
/// Returns [`Error::Retry`] where `host` is unreachable, and [`Error::Reject`] where it holds no
/// such blob.
pub async fn hold(hash: &Hash, host: &str) -> Result<()> {
    Ok(store::hold(hash.0.to_vec(), host.into()).await?)
}

/// Returns the blob the kernel describes.
fn blob(blob: store::Blob) -> Result<Blob> {
    let size = blob.hash.len();
    let hash = blob
        .hash
        .try_into()
        .map_err(|_| Error::Reject(format!("a blob's hash of {size} bytes")))?;
    Ok(Blob {
        hash: Hash(hash),
        size: blob.size,
        media_type: blob.media_type,
    })
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_hash_is_written_and_parsed() {
        let hash = Hash::of(b"locket");
        assert_eq!(hash.to_string().parse::<Hash>(), Ok(hash));
        assert!("00".parse::<Hash>().is_err());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Hash dd4363a16c5b5741
            Blob 98229ff3d9175c6c
        "#]].assert_eq(&schemas!(Hash, Blob));
    }
}
