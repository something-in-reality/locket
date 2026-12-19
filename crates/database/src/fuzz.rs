//! The decoders of the values a member reads from another member or from its store, as the fuzz
//! target `database` runs them. Only cargo-fuzz sets `cfg(fuzzing)`.
//!
//! Each function decodes its bytes as the postcard encoding of one type and returns the encoding
//! of the value decoded, or `None` if the bytes are refused.

use schema::TopicName;
use schema::database::{Append, Offset, Read, Subscribe};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::peer::{Appending, Delivery, Follow, Forwarded};
use crate::store::Stored;

/// Decodes `bytes` as a `T` and returns the encoding of the value decoded.
pub(crate) fn encoded<T: Serialize + DeserializeOwned>(bytes: &[u8]) -> Option<Vec<u8>> {
    let value: T = schema::decode(bytes).ok()?;
    Some(schema::encode(&value))
}

/// Decodes `bytes` as an append forwarded to the primary with its author.
pub fn forwarded_append(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Forwarded<Append>>(bytes)
}

/// Decodes `bytes` as a subscription forwarded to the primary with its author.
pub fn forwarded_subscribe(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Forwarded<Subscribe>>(bytes)
}

/// Decodes `bytes` as a read of a body forwarded to the primary with its author.
pub fn forwarded_read(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Forwarded<Read>>(bytes)
}

/// Decodes `bytes` as a follower's request for the events after an offset.
pub fn follow(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Follow>(bytes)
}

/// Decodes `bytes` as a frame of a subscription's stream: an item, or how the subscription
/// ended.
pub fn delivery(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Delivery>(bytes)
}

/// Decodes `bytes` as a frame of a forwarded append's stream: a part of its bodies stored, or
/// the primary's answer, its outcome or the refusal.
pub fn appending(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Appending>(bytes)
}

/// Decodes `bytes` as an event, a value of `events`.
pub fn stored(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<Stored>(bytes)
}

/// Decodes `bytes` as the offset and time of the last event, the value of `position` in `meta`.
pub fn position(bytes: &[u8]) -> Option<Vec<u8>> {
    crate::store::position(bytes)
}

/// Decodes `bytes` as the store's format, the value of `format` in `meta`.
pub fn format(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<u32>(bytes)
}

/// Decodes `bytes` as an event's topic and whether it ends its batch, a value of `log`.
pub fn logged(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<(TopicName, bool)>(bytes)
}

/// Decodes `bytes` as a key's newest offset and whether that event has a value, a value of
/// `newest`.
pub fn newest(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<(Offset, bool)>(bytes)
}

/// Decodes `bytes` as the topic of an event that names a body, a value of `references`.
pub fn reference(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<TopicName>(bytes)
}

/// Decodes `bytes` as a value of `bodies`, which is empty.
pub fn body(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<()>(bytes)
}

/// Decodes `bytes` as the time the last event that names a body was deleted, a value of
/// `released`.
pub fn released(bytes: &[u8]) -> Option<Vec<u8>> {
    encoded::<u64>(bytes)
}
