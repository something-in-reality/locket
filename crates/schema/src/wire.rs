//! The messages that two kernels exchange on their endpoints: a message's head, the request it
//! carries, its answer, and the name and end of each of its streams.
//!
//! Every QUIC stream between two kernels is a sequence of frames: each frame is its length in
//! four bytes, big-endian, followed by that many bytes, at most 64 MiB. A message is one
//! bidirectional QUIC stream on [`ALPN`], which carries one frame: the postcard encoding of a
//! [`MessageHead`]. Each stream that the message carries is a unidirectional QUIC stream: a frame
//! of its [`StreamName`], then its chunks, one frame each and none empty, then an empty frame and
//! a frame of its [`End`]. A request is a message whose value is the postcard encoding of a
//! [`Request`]; the value of its answer is the postcard encoding of an [`Answer`].
//!
//! Kernels of different versions communicate during a deploy. A change to any of these shapes
//! requires a new [`ALPN`], which a kernel of the old version does not accept, so the request is
//! retried until both kernels run the new version.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Error, Name};

/// The ALPN of messages between kernels.
pub const ALPN: &[u8] = b"locket/kernel/5";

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
            StreamName c70942a794cdc8ad
            End 248459019bc76d0f
            Head a7b011d8b04cb042
            Request cc3f92aa0449365f
            Answer abf9e5ecd34c1a43
        "#]]
        .assert_eq(&schemas!(
            MessageHead,
            StreamName,
            End,
            Head,
            Request,
            Answer
        ));
    }
}
