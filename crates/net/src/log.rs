use std::fmt::Debug;
use std::pin::Pin;

use locket_core::{Digest, Entry, Event, Position, Prefix, Signed};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;

/// The functions of the log.
pub trait Log: Debug + Send + Sync + 'static {
    /// Appends `events` atomically and returns once they are durable in the backing store.
    ///
    /// # Errors
    ///
    /// - [`Error::Conflict`]: no event is stored.
    /// - [`Error::Unavailable`]: the events may have been stored. Retrying with the same versions
    ///   stores them once.
    fn append(
        &self,
        events: Vec<Signed<Event>>,
    ) -> impl Future<Output = Result<Position, Error>> + Send;

    /// Returns at most 256 events whose key `prefix` contains, in order, tombstones included.
    ///
    /// Without `after`, returns the current event of each key. With `after`, returns the events that
    /// follow it, and waits up to 60 s for the first one.
    ///
    /// # Errors
    ///
    /// Returns an error if the log cannot be read.
    fn read(
        &self,
        prefix: &Prefix,
        after: Option<Position>,
    ) -> impl Future<Output = Result<Vec<Entry>, Error>> + Send;

    /// Stores a blob and returns its digest.
    ///
    /// # Errors
    ///
    /// Returns an error if `contents` cannot be read to its end or stored.
    fn put_blob(
        &self,
        contents: impl AsyncRead + Send + Unpin + 'static,
    ) -> impl Future<Output = Result<Digest, Error>> + Send;

    /// Returns the contents of a blob from `offset`.
    ///
    /// The caller compares the digest.
    ///
    /// # Errors
    ///
    /// Returns an error if the log does not contain the blob.
    fn get_blob(
        &self,
        digest: Digest,
        offset: u64,
    ) -> impl Future<Output = Result<Contents, Error>> + Send;
}

/// The contents of a blob. Reading fails if the transfer ends early.
pub type Contents = Pin<Box<dyn AsyncRead + Send>>;

/// An error that a function of the log returns.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum Error {
    /// A version is not the successor of its key's current version.
    #[error("a version is not the successor of its key's current version")]
    Conflict,
    /// The operation can succeed later.
    #[error("the log is unavailable: {0}")]
    Unavailable(String),
    /// The operation cannot succeed unchanged.
    #[error("rejected: {0}")]
    Rejected(String),
}
