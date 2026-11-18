//! The log's wire protocol, irpc over an iroh connection: a writer's stream of appends to one
//! topic, each authorized as it arrives and each optionally conditional on the topic's newest
//! record, and a subscription to one topic from an offset.

use irpc::channel::mpsc;
use irpc::rpc_requests;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;
use crate::record::Record;

/// The requests the log answers.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Protocol {
    /// Opens a stream of appends to `topic`. The log answers each [`Payload`] the client sends:
    /// with [`Answer::Appended`] once it is stored, [`Answer::Conflict`] when it is conditional
    /// and the topic has moved past its end, or [`Answer::Refused`] when the author is outside
    /// the topic's writers as the payload arrives. A store failure ends the stream unanswered.
    #[rpc(tx = mpsc::Sender<Answer>, rx = mpsc::Receiver<Payload>)]
    #[wrap(Append)]
    Append {
        /// The topic the stream appends to.
        topic: String,
    },
    /// Subscribes to `topic` from `from`. `log` is the log the subscriber followed, when it
    /// followed one. A store failure ends the stream unanswered.
    #[rpc(tx = mpsc::Sender<Item>)]
    #[wrap(Subscribe)]
    Subscribe {
        /// The topic.
        topic: String,
        /// The first offset the subscriber reads.
        from: Offset,
        /// The id of the log the subscriber followed.
        log: Option<u128>,
    },
}

/// One append on a stream: the encoded payload, and for a conditional append, the offset at or
/// after which the topic must hold no record for the payload to be stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Payload {
    /// The payload, encoded.
    pub(crate) bytes: Vec<u8>,
    /// The offset the topic's records must end before, when the append is conditional.
    pub(crate) end: Option<Offset>,
}

/// What the log answers one append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Answer {
    /// The payload is stored at this offset.
    Appended(Offset),
    /// Nothing is stored: the append is conditional, and the topic's newest record, at this
    /// offset, is at or after its end.
    Conflict(Offset),
    /// The append is refused, for the reason given.
    Refused(String),
}

/// What a subscription carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Item {
    /// The subscription follows the log of this id, from the offset asked for.
    Opened(u128),
    /// The subscriber followed another log: the subscription follows the log of this id, from
    /// the first offset.
    Wiped(u128),
    /// The subscription is refused, for the reason given.
    Refused(String),
    /// A record, its payload encoded.
    Record(Record<Vec<u8>>),
    /// Every record that existed when the subscription opened has been sent; live records follow.
    CaughtUp,
}
