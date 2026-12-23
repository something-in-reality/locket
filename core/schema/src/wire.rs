//! The messages that two kernels exchange, and that a program of a host exchanges with its kernel.
//!
//! Every QUIC stream between two kernels is a sequence of frames: a length in four bytes,
//! big-endian, then that many bytes, at most 64 MiB. A message is one bidirectional stream on
//! [`ALPN`] with one frame, a [`MessageHead`]. Each stream that the message carries is a
//! unidirectional stream: a frame of its [`StreamName`], its chunks, one frame each and none empty,
//! an empty frame, and a frame of its [`End`]. The value of a request is a [`Request`], and that of
//! its answer an [`Answer`]. A request of `wasi:http/handler` has its method, URI and headers as
//! its values, as `http-serde` encodes them, and its body as its one stream.
//!
//! A program reaches its kernel through a Unix socket. A connection is multiplexed by yamux, whose
//! streams carry the same frames, and carries one message, a [`Call`], and its [`Answer`].
//!
//! A change to any of these shapes takes a new [`ALPN`]. During a deploy a kernel of the old
//! version does not accept it, and the request is retried until both run the new one.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Error, Interface, Name, ParseError, UserName};

/// The ALPN of messages between kernels.
pub const ALPN: &[u8] = b"locket/kernel/7";

/// The head of a message, or of its answer: its value, and how many streams it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MessageHead {
    pub value: Vec<u8>,
    pub streams: u32,
}

/// The first frame of a stream that a message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct StreamName {
    /// The id of the message's QUIC stream.
    pub message: u64,
    pub index: u32,
}

/// How a stream ended: cleanly, or with the writer's error.
pub type End = Result<(), Error>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Head {
    /// That of the declaration which the sending kernel applies.
    pub serial: Option<u64>,
    pub sender: Sender,
    pub target: Name,
    pub interface: Interface,
    pub function: String,
}

/// The sender of a request, as the sending kernel names it.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum Sender {
    Component(Name),
    User(UserName),
}

impl Schema for Sender {
    const SCHEMA: &'static postcard_schema::schema::NamedType = String::SCHEMA;
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Sender::Component(component) => component.fmt(f),
            Sender::User(user) => write!(f, "user:{user}"),
        }
    }
}

impl FromStr for Sender {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Sender, ParseError> {
        match text.strip_prefix("user:") {
            Some(user) => user.parse().map(Sender::User),
            None => match text.parse() {
                Ok(component) => Ok(Sender::Component(component)),
                Err(error) => Err(
                    ParseError::new("sender: `<component>` or `user:<user>`", text)
                        .with_source(error),
                ),
            },
        }
    }
}

/// A call of a program of a host, whose kernel adds the user who runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Call {
    /// `None` for the one component that answers the interface.
    pub component: Option<Name>,
    /// `None` for the host that the declaration gives.
    pub host: Option<Name>,
    pub interface: Interface,
    pub function: String,
    pub values: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request {
    pub head: Head,
    pub values: Vec<u8>,
}

pub type Answer = Result<Vec<u8>, Error>;

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_component_is_sent_as_its_name_and_a_user_as_no_component_is_named() {
        let component = Sender::Component(Name::from_static("nixos"));
        let user = Sender::User("alice".parse().expect("a user"));
        assert_eq!(crate::encode(&component), crate::encode(&"nixos"));
        assert_eq!(crate::encode(&user), crate::encode(&"user:alice"));
        for sender in [component, user] {
            assert_eq!(crate::decode::<Sender>(&crate::encode(&sender)), Ok(sender));
        }
        assert!("user:alice".parse::<Name>().is_err());
        assert!("user:Alice".parse::<Sender>().is_err());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            MessageHead 29339071de8d5f12
            StreamName c70942a794cdc8ad
            End 248459019bc76d0f
            Head a7b011d8b04cb042
            Request cc3f92aa0449365f
            Call faaf4fd5f401049a
            Answer abf9e5ecd34c1a43
        "#]]
        .assert_eq(&schemas!(
            MessageHead,
            StreamName,
            End,
            Head,
            Request,
            Call,
            Answer
        ));
    }
}
