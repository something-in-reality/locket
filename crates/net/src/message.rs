//! [`Message`] and its streams.

use std::fmt;

use bytes::Bytes;
use futures::stream::BoxStream;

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

impl<T> Message<T> {
    /// Returns the message with `f` of its value as its value, and the same streams.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Message<U> {
        Message {
            value: f(self.value),
            streams: self.streams,
        }
    }

    /// Returns the message with `f` of its value as its value, and the same streams, or the error
    /// `f` returns.
    ///
    /// # Errors
    ///
    /// Returns the error of `f`.
    pub fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Message<U>, E> {
        Ok(Message {
            value: f(self.value)?,
            streams: self.streams,
        })
    }
}

impl<T: Default> Default for Message<T> {
    /// Returns a message containing the default value and no streams, which is what
    /// [`std::mem::take`] leaves in place of a message it takes.
    fn default() -> Message<T> {
        Message::from(T::default())
    }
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
