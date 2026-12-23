//! The messages that two kernels exchange on their endpoints, and that a program of a host exchanges
//! with its kernel: a message's head, the request it carries, its answer, and the name and end of
//! each of its streams.
//!
//! Every QUIC stream between two kernels is a sequence of frames: each frame is its length in
//! four bytes, big-endian, followed by that many bytes, at most 64 MiB. A message is one
//! bidirectional QUIC stream on [`ALPN`], which carries one frame: the postcard encoding of a
//! [`MessageHead`]. Each stream that the message carries is a unidirectional QUIC stream: a frame
//! of its [`StreamName`], then its chunks, one frame each and none empty, then an empty frame and
//! a frame of its [`End`]. A request is a message whose value is the postcard encoding of a
//! [`Request`]; the value of its answer is the postcard encoding of an [`Answer`]. A request of
//! `wasi:http/handler`, which the kernel carries to an app on another host, has its method, URI and
//! headers as its values, as `http-serde` encodes them, and the body as its one stream; its response
//! has its status, its headers and the body.
//!
//! A program of a host reaches its kernel through a Unix socket. A connection to it carries one
//! message, whose value is the postcard encoding of a [`Call`], and its answer, an [`Answer`].
//! The connection is multiplexed by yamux, and each of its streams carries the same frames as a
//! QUIC stream between two kernels.
//!
//! Kernels of different versions communicate during a deploy. A change to any of these shapes
//! requires a new [`ALPN`], which a kernel of the old version does not accept, so the request is
//! retried until both kernels run the new version.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Error, Interface, Name, ParseError, UserName};

/// The ALPN of messages between kernels.
pub const ALPN: &[u8] = b"locket/kernel/7";

/// The head of a message, or of its answer: its value, and the number of streams it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MessageHead {
    /// The value.
    pub value: Vec<u8>,
    /// The number of streams it carries.
    pub streams: u32,
}

/// The first frame of a stream that a message carries: which message carries it, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct StreamName {
    /// The id of the message's QUIC stream.
    pub message: u64,
    /// The stream's index among the message's streams.
    pub index: u32,
}

/// The way a stream carried by a message ended: cleanly, or with the writer's error.
pub type End = Result<(), Error>;

/// The head of a request: the declaration its sender acts on, its sender, and the function of
/// the target that it calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Head {
    /// The serial of the declaration the sending kernel applies, or `None` if it applies none.
    ///
    /// A kernel whose own declaration is older answers [`Error::Retry`] where it would refuse
    /// the request, because the declaration it has yet to apply may admit it.
    pub serial: Option<u64>,
    /// Who sends it, on the sending kernel.
    pub sender: Sender,
    /// The target component.
    pub target: Name,
    /// The interface of the target that the request calls, as a world names it.
    pub interface: Interface,
    /// The function of the interface that the request calls.
    pub function: String,
}

/// The sender of a request, as the sending kernel names it. It is encoded as its text.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum Sender {
    /// A component of the kernel, written as its name.
    Component(Name),
    /// A user of the kernel's host, written `user:alice`.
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

    /// Parses `<component>` or `user:<user>`.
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

/// A call that a program of a host makes through its kernel, which adds the user who runs the
/// program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Call {
    /// The component that answers it, or `None` for the one that answers the interface, where one
    /// alone does.
    pub component: Option<Name>,
    /// The host whose component answers it, or `None` where the declaration places one for this
    /// host.
    pub host: Option<Name>,
    /// The interface, as a world names it.
    pub interface: Interface,
    /// The function of the interface.
    pub function: String,
    /// The postcard encoding of the function's arguments.
    pub values: Vec<u8>,
}

/// A request, the value of a message: its head, and the postcard encoding of its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request {
    /// The target and function that the request calls.
    pub head: Head,
    /// The postcard encoding of the values.
    pub values: Vec<u8>,
}

/// The answer to a request, the value of its message: the postcard encoding of the values, or
/// the target's error.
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
