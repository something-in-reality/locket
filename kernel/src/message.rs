//! A [`Message`]'s value as its postcard, and back.

use schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Message;

/// Returns `message` with its value's postcard in place of its value.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the value does not encode.
pub(crate) fn encode<T: Serialize>(message: Message<T>) -> Result<Message> {
    let value = postcard::to_stdvec(&message.value)
        .map_err(|error| Error::Reject(format!("the values do not encode: {error}")))?;
    Ok(Message {
        value,
        streams: message.streams,
    })
}

/// Returns `message` with the value its postcard holds in place of its postcard.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the bytes are not the postcard of a `T`, whole.
pub(crate) fn decode<T: DeserializeOwned>(message: Message) -> Result<Message<T>> {
    Ok(Message {
        value: schema::decode(&message.value)?,
        streams: message.streams,
    })
}
