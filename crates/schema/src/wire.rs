//! The messages that two kernels exchange on their endpoints: a message's head, the request it
//! carries, its answer, and the way each of its streams ended.
//!
//! A message is one bidirectional QUIC stream on [`ALPN`]. The sender writes the length of a
//! [`MessageHead`] as four little-endian bytes, then its postcard encoding. Each stream that the
//! message carries is a unidirectional QUIC stream whose first twelve bytes are the message's
//! stream id and the stream's index, little-endian. Its chunks follow, each preceded by its length
//! in four bytes, then a length of zero and the postcard encoding of its [`End`]. A request is a
//! message whose value is the postcard encoding of a [`Request`]; the value of its answer is the
//! postcard encoding of an [`Answer`].
//!
//! Kernels of different versions communicate during a deploy. A change to any of these shapes
//! requires a new [`ALPN`], which a kernel of the old version does not accept, so the request is
//! retried until both kernels run the new version.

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

/// The way a stream carried by a message ended: cleanly, or with the writer's error.
pub type End = Result<(), Error>;

/// The head of a request: its sender, and the function of the target that it calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Head {
    /// The sending component, on the sending kernel.
    pub sender: Name,
    /// The target component.
    pub target: Name,
    /// The interface of the target that the request calls, as a world names it.
    pub interface: String,
    /// The function of the interface that the request calls.
    pub function: String,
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
