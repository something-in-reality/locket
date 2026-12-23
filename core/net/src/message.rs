//! [`Message`] and its streams.

use std::fmt;

use bytes::Bytes;
use futures::stream::BoxStream;

/// The bytes of a stream that a message carries, in order. It ends cleanly if it yields no more
/// items, and otherwise with the last error it yields.
pub type Pipe = BoxStream<'static, schema::Result<Bytes>>;

/// A message between two endpoints: a value, and the bytes of each stream it carries, in the order
/// the value refers to them. An error from a stream's writer reaches its reader unchanged, and a
/// transport failure becomes a [`schema::Error`].
pub struct Message<T = Vec<u8>> {
    pub value: T,
    pub streams: Vec<Pipe>,
}

impl<T> Message<T> {
    /// Returns the message with `f` of its value, and the same streams.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Message<U> {
        Message {
            value: f(self.value),
            streams: self.streams,
        }
    }

    /// Returns the message with `f` of its value, and the same streams, or the error `f` returns.
    pub fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Message<U>, E> {
        Ok(Message {
            value: f(self.value)?,
            streams: self.streams,
        })
    }
}

impl<T> From<T> for Message<T> {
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
