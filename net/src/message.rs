//! [`Message`], its [`Pipe`]s, and a protocol's [`Stream`].

use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite};

/// The bytes of a stream, in order, and how it ended: clean where it yields no more, and with
/// the error it yields last otherwise. A writer's own error reaches the reader as it is; a
/// transport's failure is [`schema::Error::Retry`] where [`Error::is_transient`] holds, and
/// [`schema::Error::Reject`] otherwise.
///
/// [`Error::is_transient`]: crate::Error::is_transient
pub type Pipe = Pin<Box<dyn futures::Stream<Item = schema::Result<Bytes>> + Send>>;

/// One message between two endpoints: its value, and the bytes of each stream it carries in
/// the order the value lays them out. On the wire the value is bytes.
pub struct Message<T = Vec<u8>> {
    /// The value.
    pub value: T,
    /// The streams, in order.
    pub streams: Vec<Pipe>,
}

impl<T> From<T> for Message<T> {
    /// Returns the message of `value`, with no stream.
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

/// A stream of bytes each way between two endpoints, of a protocol beside messages.
pub struct Stream {
    /// What this side writes. Dropping it ends what the peer reads.
    pub send: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    /// What the peer writes.
    pub recv: Pin<Box<dyn AsyncRead + Send + Sync>>,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}
