//! [`Message`], its [`Pipe`]s, and a protocol's [`Stream`].

use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::Result;

/// The bytes of a stream, in order, and how it ended: clean where it yields no more, and with
/// the error it yields last otherwise.
pub type Pipe = Pin<Box<dyn futures::Stream<Item = Result<Bytes>> + Send>>;

/// One message between two endpoints: its bytes, and the bytes of each stream it carries.
pub struct Message {
    /// The bytes.
    pub bytes: Vec<u8>,
    /// The streams, in order.
    pub streams: Vec<Pipe>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("bytes", &self.bytes.len())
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
