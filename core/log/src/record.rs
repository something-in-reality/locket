//! [`Record`], [`Payload`] and [`Undecoded`].

use std::marker::PhantomData;

use identity::{EndpointId, Format};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;
use crate::topic::Topic;

/// The payloads of one topic: a persisted [`Format`], named by its topic.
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
///     const TOPIC: log::Topic = log::Topic::from_static("note");
/// }
/// ```
pub trait Payload: Format + Send + 'static {
    /// The topic the payloads are appended to.
    const TOPIC: Topic;
}

/// A payload of `T`'s format, undecoded.
///
/// A fold of `T` skips each record `T` cannot read; a fold of `Undecoded<T>` holds every record,
/// so its reader can show one it cannot read with the reason, as `locket diff` warns of a newest
/// `Declaration` it cannot read.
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
///     const TOPIC: log::Topic = log::Topic::from_static("note");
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

impl<T: Format> Undecoded<T> {
    /// Decodes the payload as `T`.
    ///
    /// # Errors
    ///
    /// The errors of `T`'s [`Format::decode`].
    pub fn decoded(&self) -> identity::Result<T> {
        T::decode(&self.bytes)
    }
}

impl<T: Format> Format for Undecoded<T> {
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
    const TOPIC: Topic = T::TOPIC;
}

/// A payload as the log stores it, with its offset, time and author.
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
    pub(crate) fn decode<T: Format>(self) -> identity::Result<Record<T>> {
        Ok(Record {
            offset: self.offset,
            time: self.time,
            author: self.author,
            payload: T::decode(&self.payload)?,
        })
    }
}
