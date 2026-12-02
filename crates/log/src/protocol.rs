//! The log's wire protocol, irpc over an iroh connection: a writer's stream of appends to one
//! topic, each authorized as it arrives and each optionally conditional on the topic's newest
//! record, a subscription to one topic from an offset, and a follower's stream of every record
//! from an offset, which the leader ends with its end marker.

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
    /// Follows the log from `from`: the log answers with [`Followed::Opened`], or
    /// [`Followed::Refused`] when the follower is outside the log's followers, then sends every
    /// record of every topic from `from` in offset order and each as it is stored. Once the log
    /// has ended on its store, it sends [`Followed::End`] after its last record, and the
    /// follower answers with the end once it leads from it. A store failure ends the stream.
    #[rpc(tx = mpsc::Sender<Followed>, rx = mpsc::Receiver<Offset>)]
    #[wrap(Follow)]
    Follow {
        /// The first offset the follower reads.
        from: Offset,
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
    Reset(u128),
    /// The subscription is refused, for the reason given.
    Refused(String),
    /// A record, its payload encoded.
    Record(Record<Vec<u8>>),
    /// Every record that existed when the subscription opened has been sent; live records follow.
    Live,
}

/// What a follower's stream carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Followed {
    /// The stream follows the log of this id.
    Opened(u128),
    /// The stream is refused, for the reason given.
    Refused(String),
    /// A record of the topic named, its payload encoded.
    Record(String, Record<Vec<u8>>),
    /// The log has ended on its leader's store at this offset, after the last record sent: the
    /// follower leads from it.
    End(Offset),
}
