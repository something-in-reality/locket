//! `locket:blob@1`: content by hash.
//!
//! Content is added as an upload, in ranges, and named by its BLAKE3 hash once committed. It is
//! read in ranges, each of which `blob` verifies against the hash before it returns it, so a
//! transfer that stops resumes where it stopped. A request carries at most [`CHUNK`] bytes of
//! content.
//!
//! `blob` keeps what is pinned ([`pin`](crate::pin)), and anything else for at least [`GRACE`]
//! after it was added or unpinned.

use std::time::Duration;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Blob, Client, Error, Hash, Result};

/// The most bytes of content one request or response carries.
pub const CHUNK: u32 = 1 << 20;

/// How long `blob` keeps content nothing pins, at the least.
pub const GRACE: Duration = Duration::from_hours(24);

/// A request of `blob`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Begins an upload. Gets [`Response::Upload`].
    Begin,
    /// Writes `bytes` at `offset` of an upload the sender began: at its end, or over what it
    /// holds, which they must equal. Gets [`Response::Size`].
    Append {
        /// The upload.
        upload: u64,
        /// Where the bytes start; at most the upload's size.
        offset: u64,
        /// At most [`CHUNK`] bytes.
        bytes: Vec<u8>,
    },
    /// Ends an upload the sender began: its content is a blob. Gets [`Response::Blob`].
    Commit {
        /// The upload.
        upload: u64,
        /// The content's media type.
        media_type: String,
    },
    /// Describes the blob of a hash. Gets [`Response::Stat`].
    Stat(Hash),
    /// Reads a range of a blob. Gets [`Response::Bytes`]; a blob `blob` does not hold is
    /// rejected.
    Read {
        /// The blob's hash.
        hash: Hash,
        /// Where the range starts.
        offset: u64,
        /// The range's length: at most [`CHUNK`].
        len: u32,
    },
}

impl crate::Request for Request {
    const PACKAGE: &'static str = "locket:blob@1";
    type Response = Response;
}

/// A response of `blob`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response {
    /// The upload begun.
    Upload(u64),
    /// The upload's size after the write.
    Size(u64),
    /// The blob an upload became.
    Blob(Blob),
    /// The blob of the hash, or `None` where `blob` holds none.
    Stat(Option<Blob>),
    /// The range's bytes: fewer than asked for where the blob ends first.
    Bytes(Vec<u8>),
}

impl Hash {
    /// Returns the hash of `content`.
    pub fn of(content: &[u8]) -> Hash {
        Hash(*blake3::hash(content).as_bytes())
    }
}

/// Adds `content` to `blob` and returns its blob.
pub async fn add(client: &impl Client, media_type: &str, content: &[u8]) -> Result<Blob> {
    let Response::Upload(upload) = client.send(&Request::Begin).await? else {
        return Err(unexpected());
    };
    let mut offset = 0;
    for bytes in content.chunks(CHUNK as usize) {
        let request = Request::Append { upload, offset, bytes: bytes.to_vec() };
        let Response::Size(size) = client.send(&request).await? else {
            return Err(unexpected());
        };
        offset = size;
    }
    let request = Request::Commit { upload, media_type: media_type.into() };
    match client.send(&request).await? {
        Response::Blob(blob) => Ok(blob),
        _ => Err(unexpected()),
    }
}

/// Reads the whole content of `blob`, and verifies it against the blob's hash.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the content read is not the blob's.
pub async fn read(client: &impl Client, blob: &Blob) -> Result<Vec<u8>> {
    let mut content = Vec::with_capacity(blob.size as usize);
    while (content.len() as u64) < blob.size {
        let request = Request::Read { hash: blob.hash, offset: content.len() as u64, len: CHUNK };
        match client.send(&request).await? {
            Response::Bytes(bytes) if !bytes.is_empty() => content.extend(bytes),
            _ => return Err(unexpected()),
        }
    }
    if Hash::of(&content) != blob.hash {
        return Err(Error::Reject(format!("content read is not blob {}", blob.hash)));
    }
    Ok(content)
}

/// Returns the error for a response that does not answer the request sent.
fn unexpected() -> Error {
    Error::Reject("unexpected response of `blob`".into())
}
