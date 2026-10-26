//! [`Record`]: a payload as the log stores it, and [`Payload`]: the type of one topic's payloads.

use identity::{EndpointId, Format};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;

/// The payloads of one topic: a persisted [`Format`], named by its topic.
///
/// A [`Writer`](crate::Writer) appends a payload's encoding to its topic, and a reader decodes
/// each record's payload as the topic's type.
///
/// # Examples
///
/// ```
/// use identity::Format;
/// use log::Payload;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct Note {
///     text: String,
/// }
///
/// impl Format for Note {
///     const NAME: &'static str = "a note";
/// }
///
/// impl Payload for Note {
///     const TOPIC: &'static str = "note";
/// }
/// ```
pub trait Payload: Format + Send + 'static {
    /// The topic the payloads are appended to.
    const TOPIC: &'static str;
}

/// A payload as the log stores it: its offset, the log's time when it was appended, and its
/// author, the endpoint whose writer appended it.
///
/// A record's time is at least the time of the record before it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record<T> {
    /// Where the record sits in the log.
    pub offset: Offset,
    /// The log's clock when the record was appended.
    pub time: Timestamp,
    /// The endpoint that appended it.
    pub author: EndpointId,
    /// What it holds.
    pub payload: T,
}

impl Record<Vec<u8>> {
    /// Decodes the payload as `T`.
    pub(crate) fn decode<T: Payload>(self) -> crate::Result<Record<T>> {
        let payload = T::decode(&self.payload).map_err(|source| crate::Error::Payload {
            offset: self.offset,
            source,
        })?;
        Ok(Record {
            offset: self.offset,
            time: self.time,
            author: self.author,
            payload,
        })
    }
}
