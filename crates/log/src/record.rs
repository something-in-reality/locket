//! [`Record`]: a payload as the log stores it, [`Payload`]: the type of one topic's payloads, and
//! [`Undecoded`]: a topic's payloads as their bytes.

use std::marker::PhantomData;

use identity::{EndpointId, Format, Level};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;

/// The payloads of one topic: a persisted [`Format`], named by its topic and by the level whose
/// endpoints author it.
///
/// A [`Writer`](crate::Writer) appends a payload's encoding to its topic, and a fold decodes each
/// record's payload as the topic's type. A [`Log<A>`](crate::Log) writes the topics whose
/// [`Payload::Author`] is `A` and reads every topic.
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
///     type Author = identity::Host;
/// }
/// ```
pub trait Payload: Format + Send + 'static {
    /// The topic the payloads are appended to.
    const TOPIC: &'static str;

    /// The level whose endpoints append the payloads: [`Host`](identity::Host) for a host's
    /// records, [`Cluster`](identity::Cluster) for those of a process the cluster's key admits.
    type Author: Level;
}

/// A payload of `T`'s topic as the log holds it, undecoded: its format is its bytes as they are.
///
/// A fold of `T` skips each record `T` fails to read. A fold of `Undecoded<T>` holds every record
/// of the topic, and its reader decodes each itself, so it shows a record it cannot read with the
/// reason, as `belmont read` does.
///
/// # Examples
///
/// ```
/// use identity::Format;
/// use log::{Payload, Undecoded};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, PartialEq, Serialize, Deserialize)]
/// struct Note(String);
///
/// impl Format for Note {
///     const NAME: &'static str = "a note";
/// }
///
/// impl Payload for Note {
///     const TOPIC: &'static str = "note";
///     type Author = identity::Host;
/// }
///
/// let read = Undecoded::<Note>::decode(&Note("hello".into()).encode())?;
/// assert_eq!(read.decoded()?, Note("hello".into()));
/// let unread = Undecoded::<Note>::decode(b"\x00\xff")?;
/// assert!(unread.decoded().is_err());
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Undecoded<T> {
    bytes: Vec<u8>,
    #[serde(skip)]
    payload: PhantomData<fn() -> T>,
}

impl<T: Payload> Undecoded<T> {
    /// Decodes the payload as `T`.
    ///
    /// # Errors
    ///
    /// What `T`'s [`Format::decode`] refuses.
    pub fn decoded(&self) -> identity::Result<T> {
        T::decode(&self.bytes)
    }
}

impl<T: Payload> Format for Undecoded<T> {
    const NAME: &'static str = T::NAME;
    const VERSION: u32 = T::VERSION;

    /// Returns the payload's bytes.
    fn encode(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    /// Holds `bytes` as they are.
    fn decode(bytes: &[u8]) -> identity::Result<Self> {
        Ok(Undecoded {
            bytes: bytes.to_owned(),
            payload: PhantomData,
        })
    }
}

impl<T: Payload> Payload for Undecoded<T> {
    const TOPIC: &'static str = T::TOPIC;
    type Author = T::Author;
}

/// A payload as the log stores it: its offset, the log's time when it was appended, and its
/// author, the endpoint that appended it.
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
    pub(crate) fn decode<T: Payload>(self) -> identity::Result<Record<T>> {
        Ok(Record {
            offset: self.offset,
            time: self.time,
            author: self.author,
            payload: T::decode(&self.payload)?,
        })
    }
}
