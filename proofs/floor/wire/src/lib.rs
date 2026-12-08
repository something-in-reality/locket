//! The `store` guest's requests and replies: postcard over its one `answer` function. And the
//! bytes the streaming guests send, which a test computes again.

use serde::{Deserialize, Serialize};

/// The bytes a streaming guest writes in one write.
pub const CHUNK: usize = 64 * 1024;

/// Returns the `length` bytes of the pattern at `offset`.
pub fn pattern(offset: u64, length: usize) -> Vec<u8> {
    (offset..offset + length as u64).map(|at| (at % 251) as u8).collect()
}

/// A request of the `store` guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Appends the records in one durable transaction.
    Append(Vec<Vec<u8>>),
    /// Reads the record at an offset.
    Read(u64),
    /// Counts the records.
    Count,
}

/// A reply of the `store` guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// The offset of the first record appended.
    Appended(u64),
    /// The record at the offset read, where one is.
    Record(Option<Vec<u8>>),
    /// The number of records.
    Count(u64),
}

/// Returns `value` as postcard.
pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("a request or reply encodes")
}

/// Returns the value `bytes` encode.
pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, postcard::Error> {
    postcard::from_bytes(bytes)
}
