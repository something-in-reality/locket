use std::str::FromStr;

use derive_more::{Display, From, FromStr};
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{AppName, HostName, Json, ParseError, Signed, Timestamp};

/// A signed, immutable record in the log.
///
/// An event sets the value of its key and supersedes the key's previous event. An event with neither a
/// value nor a blob is a *tombstone*, which removes the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// The key that this event sets, at most 512 bytes.
    pub key: Key,
    /// The version of the key: 1 for its first event, then one more than the event that it supersedes.
    pub version: u64,
    /// The value, at most 1 MiB. The JSON value `null` is a value.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    pub value: Option<Json>,
    /// The BLAKE3 digest of a blob, which was stored before the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<Digest>,
    /// The time at which the signer created the event.
    pub time: Timestamp,
}

/// The place of an event in the log: 1 for the first event, then one more for each.
pub type Position = u64;

/// An event as the log returns it.
///
/// The position is assigned by the log and is not covered by the signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The position of the event.
    pub position: Position,
    /// The event as its signer signed it.
    pub event: Signed<Event>,
}

/// The key of an event.
///
/// Parsing and decoding reject a key of more than 512 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Display, SerializeDisplay, DeserializeFromStr)]
pub enum Key {
    /// `deployment`: the desired state of the locket.
    #[display("deployment")]
    Deployment,
    /// `host/<name>/<path>`: written by this host.
    #[display("host/{_0}/{_1}")]
    Host(HostName, String),
    /// `<app>/<path>`: written by this app.
    #[display("{_0}/{_1}")]
    App(AppName, String),
}

impl FromStr for Key {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Key, ParseError> {
        let invalid = || ParseError {
            expected: "`deployment`, `host/<name>/<path>` or `<app>/<path>`, at most 512 bytes",
            found: text.to_owned(),
        };
        match text.split_once('/') {
            _ if text.len() > 512 => Err(invalid()),
            None if text == "deployment" => Ok(Key::Deployment),
            None => Err(invalid()),
            Some(("host", rest)) => {
                let (host, path) = rest.split_once('/').ok_or_else(invalid)?;
                Ok(Key::Host(host.parse()?, path.to_owned()))
            }
            Some((app, path)) => Ok(Key::App(app.parse()?, path.to_owned())),
        }
    }
}

/// The BLAKE3 digest of a blob, written as 64 hexadecimal digits.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Display,
    From,
    FromStr,
    SerializeDisplay,
    DeserializeFromStr,
)]
pub struct Digest(blake3::Hash);

impl Digest {
    /// Returns the digest of `contents`.
    #[must_use]
    pub fn of(contents: &[u8]) -> Digest {
        Digest(blake3::hash(contents))
    }
}
