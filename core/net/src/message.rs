use std::fmt;

use bytes::Bytes;
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt as _};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Chunks of bytes, each as it was sent.
///
/// It ends with an error if the sender ended it with one, or if the call was cut short.
pub type Body = BoxStream<'static, schema::Result<Bytes>>;

/// Returns the body that has each of `items` as a chunk.
pub fn body_of<T: Serialize>(
    items: impl Stream<Item = schema::Result<T>> + Send + 'static,
) -> Body {
    items.map(|item| Ok(schema::encode(&item?).into())).boxed()
}

/// Returns the items of `body`, which has each as a chunk.
pub fn items_of<T: DeserializeOwned>(
    body: Body,
) -> impl Stream<Item = schema::Result<T>> + Send + 'static {
    body.map(|chunk| Ok(schema::decode(&chunk?)?))
}

/// A value, and the bytes that follow it.
pub struct Message<T = Vec<u8>> {
    pub value: T,
    pub body: Body,
}

impl<T> Message<T> {
    /// Returns the message with `f` applied to its value.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Message<U> {
        Message {
            value: f(self.value),
            body: self.body,
        }
    }

    /// Returns the message with `f` applied to its value, or the error of `f`.
    pub fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Message<U>, E> {
        Ok(Message {
            value: f(self.value)?,
            body: self.body,
        })
    }
}

impl<T> From<T> for Message<T> {
    /// Returns a message of `value` with an empty body.
    fn from(value: T) -> Message<T> {
        Message {
            value,
            body: stream::empty().boxed(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Message<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("value", &self.value)
            .finish_non_exhaustive()
    }
}
