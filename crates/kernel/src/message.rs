//! Conversion of a [`Message`]'s value to and from its postcard encoding.

use schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Message;

/// Returns `message` with its value replaced by the value's postcard encoding.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the value fails to encode.
pub(crate) fn encode<T: Serialize>(message: Message<T>) -> Result<Message> {
    let value = postcard::to_stdvec(&message.value)
        .map_err(|error| Error::Reject(format!("failed to encode values: {error}")))?;
    Ok(Message {
        value,
        streams: message.streams,
    })
}

/// Returns `message` with its postcard-encoded value replaced by the decoded value.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the bytes are not exactly the postcard encoding of a `T`.
pub(crate) fn decode<T: DeserializeOwned>(message: Message) -> Result<Message<T>> {
    Ok(Message {
        value: schema::decode(&message.value)?,
        streams: message.streams,
    })
}
