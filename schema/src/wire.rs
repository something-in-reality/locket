//! What two kernels send each other on their endpoints: a message's head, the request it carries,
//! its answer, and how each stream it carries ended.
//!
//! A message is one bidirectional QUIC stream on [`ALPN`]. Its sender writes the length of a
//! [`MessageHead`], little-endian in four bytes, then its postcard. Each stream the message carries
//! is a unidirectional QUIC stream whose first twelve bytes name its message's stream id and its
//! index, little-endian; then come its chunks, each after its length in four bytes, then a length
//! of zero and the postcard of its [`End`]. A request is a message whose value is the postcard of
//! a [`Request`]; its answer's is the postcard of an [`Answer`].
//!
//! Two kernels of different versions meet during a deploy. A change of any of these shapes is a
//! new [`ALPN`], which a kernel of the old version does not accept: the request is retried until
//! both run the new one.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Error, Name};

/// The ALPN of messages between kernels.
pub const ALPN: &[u8] = b"locket/kernel/4";

/// The head of a message, or of its answer: its value, and the number of streams it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MessageHead {
    /// The value.
    pub value: Vec<u8>,
    /// The number of streams it carries.
    pub streams: u32,
}

/// How a stream a message carries ended: clean, or with its writer's error.
pub type End = Result<(), Error>;

/// The head of a request: who sends it, and what of the target it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Head {
    /// The component that sends it, of the sending kernel.
    pub sender: Name,
    /// The component it is for.
    pub target: Name,
    /// The interface of the target's it calls, as a world names it.
    pub interface: String,
    /// The function of the interface it calls.
    pub function: String,
}

/// A request, a message's value: its head, and the postcard of its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request {
    /// What it reaches.
    pub head: Head,
    /// The postcard of the values.
    pub values: Vec<u8>,
}

/// The answer to a request, its message's value: the postcard of the values, or the target's
/// error.
pub type Answer = Result<Vec<u8>, Error>;

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            MessageHead 29339071de8d5f12
            End 248459019bc76d0f
            Head 9b9f7dfd4f606f73
            Request 34ad2fadbd589681
            Answer abf9e5ecd34c1a43
        "#]]
        .assert_eq(&schemas!(MessageHead, End, Head, Request, Answer));
    }
}
