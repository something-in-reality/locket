//! The messages that two kernels exchange, and that a program of a host exchanges with its kernel.
//!
//! A call is one two-way stream of bytes. Between two kernels it is a bidirectional stream of QUIC,
//! on a connection of the protocol [`ALPN`], and its value is a [`Request`]. Between a program and
//! its kernel it is a connection to a Unix socket, and its value a [`Call`]. The request goes one
//! way and the answer the other, both in one format: a sequence of frames, each a length in four
//! bytes, big-endian, then that many bytes, at most 64 MiB.
//!
//! 1. The value: a [`Request`] or a [`Call`], or the [`Answer`] to one.
//! 2. Any number of chunks, the body, none of them empty. A function that takes or returns typed
//!    items has one in each chunk.
//! 3. An empty frame, after which comes no chunk.
//! 4. The [`Ended`]: whether the body is whole, or the error that cut it short.
//!
//! The caller keeps its way of the stream open until it is done with the answer. A way that ends
//! before its [`Ended`] was cut short.
//!
//! A caller that is done with a call lets go of the stream: it stops the answer's way over QUIC, and
//! closes the connection to a socket. The other side sees that also where it has not read the
//! request, and ends what answers it.
//!
//! The value of a request of `wasi:http/handler` is its method, URI and headers, as `http-serde`
//! encodes them, and its body is the request's; the same holds for the answer's status and headers.
//!
//! A later version of any of these shapes takes the next [`ALPN`]. For one release, `Router` serves
//! the new protocol beside the old one, each with its own handler, and a kernel calls another by
//! the newest protocol that both speak: it offers both as it connects, in its order of preference
//! (`ConnectOptions::with_additional_alpns`), and the connection says which was chosen. The release
//! after that drops the old one. The command of the next release calls the `locketd` of this one, so
//! the socket has a later version too: a second socket beside the first, at a path of its own.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Error, Interface, Name, ParseError, UserName};

/// The ALPN of calls between kernels.
pub const ALPN: &[u8] = b"locket/kernel/8";

/// How a body ended: whole, or with its sender's error.
pub type Ended = Result<(), Error>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// `None` for the one component that answers the interface.
    pub component: Option<Name>,
    /// `None` for the host that the declaration gives.
    pub host: Option<Name>,
    pub interface: Interface,
    pub function: String,
    pub values: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub head: Head,
    pub values: Vec<u8>,
}

pub type Answer = Result<Vec<u8>, Error>;

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A kernel and a command of the release before read these bytes.
    #[test]
    fn the_bytes_of_a_call_and_its_answer() {
        let interface: Interface = "a:b/c@1.0.0".parse().expect("an interface");
        let head = Head {
            serial: Some(300),
            sender: Sender::Component(Name::from_static("site")),
            target: Name::from_static("kernel"),
            interface: interface.clone(),
            function: "next".to_owned(),
        };
        let call = Call {
            component: Some(Name::from_static("kernel")),
            host: None,
            interface,
            function: "next".to_owned(),
            values: vec![1, 2],
        };
        let failed = |error: fn(String) -> Error| error("no".to_owned());
        let (retry, reject) = (failed(Error::Retry), failed(Error::Reject));
        let bytes = [
            crate::encode(&Request {
                head,
                values: vec![1, 2],
            }),
            crate::encode(&call),
            crate::encode(&Answer::Ok(vec![1, 2])),
            crate::encode(&Answer::Err(retry)),
            crate::encode(&Ended::Ok(())),
            crate::encode(&Ended::Err(reject)),
        ];
        expect![[r#"
            01ac020473697465066b65726e656c0b613a622f6340312e302e30046e657874020102
            01066b65726e656c000b613a622f6340312e302e30046e657874020102
            00020102
            0100026e6f
            00
            0101026e6f"#]]
        .assert_eq(&bytes.map(hex::encode).join("\n"));
    }

    #[test]
    fn a_component_is_sent_as_its_name_and_a_user_as_no_component_is_named() {
        let component = Sender::Component(Name::from_static("nixos"));
        let user = Sender::User("user".parse().expect("a user"));
        assert_eq!(crate::encode(&component), crate::encode(&"nixos"));
        assert_eq!(crate::encode(&user), crate::encode(&"user:user"));
        for sender in [component, user] {
            assert_eq!(crate::decode::<Sender>(&crate::encode(&sender)), Ok(sender));
        }
        assert!("user:user".parse::<Name>().is_err());
        assert!("user:User".parse::<Sender>().is_err());
    }
}
