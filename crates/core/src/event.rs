use std::fmt::Display;

use jiff::{Timestamp, fmt::serde::timestamp::millisecond};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{AppName, DecodeError, Digest, Encoded, HostName, Key, Position};

/// A type whose values are published as events.
///
/// Its shape never changes. A type with another shape has another major version, such as
/// `switched@2`.
///
/// # Examples
///
/// ```
/// use locket_core::Record;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Order {
///     item: String,
///     quantity: u32,
/// }
///
/// impl Record for Order {
///     const TYPE: &'static str = "order@1";
/// }
///
/// assert_eq!(Order::key("17").to_string(), "order@1/17");
/// ```
pub trait Record: Serialize + DeserializeOwned {
    /// The name and the major version of the type, such as `switched@1`.
    const TYPE: &'static str;

    /// Returns the key of the value `id`.
    ///
    /// If `id` is empty, this is the key of the only value of the type, and the prefix of all its
    /// keys.
    #[must_use]
    fn key(id: impl Display) -> Key {
        let id = id.to_string();
        if id.is_empty() { Self::TYPE.into() } else { format!("{}/{id}", Self::TYPE).into() }
    }
}

/// The value that a key has from a position on.
///
/// It supersedes the previous event of the key. The event that no other supersedes is the *current*
/// one, unless it removes the key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// The name of the value.
    pub key: Key,
    /// The value, or `None` if the event removes it.
    pub value: Option<Encoded>,
    /// The place of the event in the log.
    pub position: Position,
    /// The time at which the log ordered the event, in milliseconds.
    #[serde(with = "millisecond::required")]
    pub time: Timestamp,
    /// The publisher of the event.
    pub author: Author,
}

impl Event {
    /// Decodes the value, which is `None` if the event removes it.
    ///
    /// # Errors
    ///
    /// Returns an error if the key has another type than `T`, or if the value is not the encoding
    /// of a `T`.
    pub fn decode<T: Record>(&self) -> Result<Option<T>, DecodeError> {
        if self.key.type_name() != T::TYPE {
            return Err(DecodeError::Type { key: self.key.clone(), expected: T::TYPE });
        }
        self.value.as_ref().map(Encoded::decode).transpose()
    }
}

/// The publisher of an event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Author {
    /// The user, from a machine with the key of the locket.
    Locket,
    /// A host.
    Host(HostName),
    /// A call of an app, and the host that ran it.
    App(Call, HostName),
}

/// A call of an app, which has the same result whenever it is repeated.
///
/// It is a function of the component and the arguments, which the configuration contains, of its
/// input, and of the values that it reads. These are the current ones before its first event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// The app.
    pub app: AppName,
    /// The position of a configuration that contains the app as the host ran it.
    pub configuration: Position,
    /// What the app has handled.
    pub input: Input,
}

/// The input of a [`Call`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    /// The event at a position.
    Event(Position),
    /// A web request. The blob contains the request, and the time and the seed of the call.
    ///
    /// The seed is random, so the digest does not disclose the request after the blob has expired.
    Request(Digest),
}
