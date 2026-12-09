//! [`Message`]: a request's or a response's values and the bytes of each stream among them.

use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use futures::Stream;
use schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The bytes of a `stream<u8>`, in order, and how it ended: cleanly where it yields no more, and
/// with the error it yields last otherwise.
pub type Pipe = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

/// A request's or a response's values, and the bytes of each stream among them, in the order the
/// values lay them out. Between the kernel and the wire, the value is the postcard of the
/// values' tuple.
pub struct Message<T> {
    /// The values.
    pub value: T,
    /// The bytes of each stream.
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

impl<T: Serialize> Message<T> {
    /// Returns the message of the postcard of its value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the value does not encode.
    pub(crate) fn encode(self) -> Result<Message<Vec<u8>>> {
        let value = postcard::to_stdvec(&self.value)
            .map_err(|error| Error::Reject(format!("the values do not encode: {error}")))?;
        Ok(Message {
            value,
            streams: self.streams,
        })
    }
}

impl Message<Vec<u8>> {
    /// Returns the message of the value its postcard holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the bytes are not the postcard of a `T`, whole.
    pub(crate) fn decode<T: DeserializeOwned>(self) -> Result<Message<T>> {
        Ok(Message {
            value: schema::decode(&self.value)?,
            streams: self.streams,
        })
    }
}
