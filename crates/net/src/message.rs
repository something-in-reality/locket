//! [`Message`], its streams, and a protocol's [`BiStream`].

use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use futures::stream::BoxStream;
use tokio::io::{AsyncRead, AsyncWrite};

/// A message between two endpoints: a value, and the bytes of each stream it carries, in the
/// order the value refers to them. On the wire the value is encoded as bytes.
///
/// A stream yields its bytes in order. It ends cleanly if it yields no more items, and otherwise
/// ends with the last error it yields. An error from the writer reaches the reader unchanged. A
/// transport failure becomes [`schema::Error::Retry`] if [`Error::is_transient`] returns true,
/// and [`schema::Error::Reject`] otherwise.
///
/// [`Error::is_transient`]: schema::Transient::is_transient
pub struct Message<T = Vec<u8>> {
    /// The value.
    pub value: T,
    /// The streams, in order.
    pub streams: Vec<BoxStream<'static, schema::Result<Bytes>>>,
}

impl<T> From<T> for Message<T> {
    /// Returns a message containing `value` and no streams.
    fn from(value: T) -> Message<T> {
        Message {
            value,
            streams: Vec::new(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Message<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("value", &self.value)
            .field("streams", &self.streams.len())
            .finish()
    }
}

/// A bidirectional byte stream between two endpoints, for a protocol other than messages.
pub struct BiStream {
    /// The half this side writes to. Dropping it ends the peer's read half.
    pub send: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    /// The half that receives what the peer writes.
    pub recv: Pin<Box<dyn AsyncRead + Send + Sync>>,
}

impl fmt::Debug for BiStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BiStream").finish_non_exhaustive()
    }
}
