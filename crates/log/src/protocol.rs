//! The log's wire protocol: irpc over an iroh connection, on each of [`crate::ALPNS`].
//!
//! The previous release's ALPN serves the same requests: its clients append on [`Protocol::Append`],
//! which commits each payload as a batch of one, and this release's clients send
//! [`Protocol::Commit`] only where the newest ALPN was negotiated.

use std::ops::Range;

use irpc::channel::{mpsc, oneshot};
use irpc::rpc_requests;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;
use crate::record::Record;

/// The requests the log answers.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Protocol {
    /// Opens a stream of appends to `topic`, as the previous release's clients write.
    ///
    /// The log answers each [`Payload`]: [`Answer::Appended`] once stored, [`Answer::Conflict`]
    /// if a conditional append's topic has moved past its end, or [`Answer::Refused`] if the
    /// author does not write the topic. A store failure ends the stream unanswered.
    #[rpc(tx = mpsc::Sender<Answer>, rx = mpsc::Receiver<Payload>)]
    #[wrap(Append)]
    Append {
        /// The topic the stream appends to.
        topic: String,
    },
    /// Subscribes to `topic` from `from`.
    ///
    /// A store failure ends the stream unanswered.
    #[rpc(tx = mpsc::Sender<Item>)]
    #[wrap(Subscribe)]
    Subscribe {
        /// The topic.
        topic: String,
        /// The first offset the subscriber reads.
        from: Offset,
        /// The id of the log the subscriber followed, if any.
        log: Option<u128>,
    },
    /// Follows the log from `from`.
    ///
    /// The log answers [`Followed::Opened`] or [`Followed::Refused`], then sends every record from
    /// `from` in offset order, new records as they are stored. Once the log has ended on its
    /// store, it sends [`Followed::End`] after its last record, and the follower answers with the
    /// end once it leads from it. A store failure ends the stream.
    #[rpc(tx = mpsc::Sender<Followed>, rx = mpsc::Receiver<Offset>)]
    #[wrap(Follow)]
    Follow {
        /// The first offset the follower reads.
        from: Offset,
    },
    /// Commits a batch: every record or none.
    ///
    /// The log answers [`Committed::Stored`] once every record is stored, at consecutive
    /// offsets in the batch's order, [`Committed::Conflict`] if a conditional record's topic
    /// holds a record at or after its end, or [`Committed::Refused`] if the batch is empty or the
    /// author does not write a record's topic. A store failure ends the request unanswered.
    #[rpc(tx = oneshot::Sender<Committed>)]
    #[wrap(Commit)]
    Commit {
        /// The batch's records, in order.
        puts: Vec<Put>,
    },
}

/// One append on a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Payload {
    /// The payload, encoded.
    pub(crate) bytes: Vec<u8>,
    /// For a conditional append, the offset the topic's records must end before.
    pub(crate) end: Option<Offset>,
}

/// What the log answers one append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Answer {
    /// The payload is stored at this offset.
    Appended(Offset),
    /// Nothing is stored: the conditional append's topic holds a record, at this offset, at or
    /// after its end.
    Conflict(Offset),
    /// The append is refused, for the reason given.
    Refused(String),
}

/// One record of a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Put {
    /// The record's topic.
    pub(crate) topic: String,
    /// The payload, encoded.
    pub(crate) bytes: Vec<u8>,
    /// For a conditional record, the offset its topic's records must end before.
    pub(crate) end: Option<Offset>,
}

/// What the log answers a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Committed {
    /// The batch is stored at these offsets.
    Stored(Range<Offset>),
    /// Nothing is stored: the conditional record at this index in the batch finds its topic
    /// holding a record, at this offset, at or after its end.
    Conflict {
        /// The record's index in the batch.
        index: usize,
        /// The topic's newest record.
        newest: Offset,
    },
    /// The batch is refused, for the reason given.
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
    /// The log has ended on the leader's store at this offset, after the last record sent; the
    /// follower leads from it.
    End(Offset),
}
