//! The log's wire protocol: irpc over an iroh connection, on [`crate::ALPN`].

use std::ops::Range;

use identity::EndpointId;
use irpc::channel::{mpsc, oneshot};
use irpc::rpc_requests;
use serde::{Deserialize, Serialize};

use crate::offset::Offset;
use crate::record::Record;
use crate::topic::Topic;

/// The requests the log answers.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Protocol {
    /// Subscribes to `topic` from `from`.
    ///
    /// The log answers [`Item::Refused`] if the subscriber does not read the topic. A store
    /// failure ends the stream unanswered.
    #[rpc(tx = mpsc::Sender<Item>)]
    #[wrap(Subscribe)]
    Subscribe {
        /// The topic.
        topic: Topic,
        /// The first offset the subscriber reads.
        from: Offset,
        /// The id of the log the subscriber followed, if any.
        log: Option<u128>,
    },
    /// Follows the store's copy of the log from `from`.
    ///
    /// The store answers [`Followed::Opened`], or [`Followed::Refused`] if the endpoint does not
    /// follow the log, then sends every record from `from` in offset order, [`Followed::Live`]
    /// once it has sent each it held when the stream opened, and new records as they are stored.
    /// A store failure ends the stream.
    #[rpc(tx = mpsc::Sender<Followed>)]
    #[wrap(Follow)]
    Follow {
        /// The first offset the follower reads.
        from: Offset,
    },
    /// Asks for the store's newest record naming a leader, which any principal may.
    #[rpc(tx = oneshot::Sender<Option<Named>>)]
    #[wrap(Leader)]
    Leader,
    /// Commits a batch: every record or none.
    ///
    /// The log answers [`Committed::Stored`] once every record is stored, at consecutive
    /// offsets in the batch's order, [`Committed::Conflict`] if a conditional record's topic
    /// holds a record at or after its end, [`Committed::Refused`] if the batch is empty or the
    /// author does not write a record's topic, or [`Committed::NotLeader`] if the store takes no
    /// append. A store failure ends the request unanswered.
    #[rpc(tx = oneshot::Sender<Committed>)]
    #[wrap(Commit)]
    Commit {
        /// The batch's records, in order.
        puts: Vec<Put>,
    },
}

/// One record of a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Put {
    /// The record's topic.
    pub(crate) topic: Topic,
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
    /// Nothing is stored: the store takes no append, and names the leader its newest record
    /// naming one names, if any.
    NotLeader(Option<EndpointId>),
}

/// A record naming a leader: its offset, and the leader it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Named {
    /// The record's offset.
    pub(crate) at: Offset,
    /// The leader it names.
    pub(crate) leader: EndpointId,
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
    /// The stream follows the log of this id, from a store that leads it if `leads`.
    Opened {
        /// The log's id.
        log: u128,
        /// Whether the store leads the log.
        leads: bool,
    },
    /// The stream is refused, for the reason given.
    Refused(String),
    /// A record of the topic named, its payload encoded.
    Record(Topic, Record<Vec<u8>>),
    /// Every record the log held when the stream opened has been sent; live records follow.
    Live,
}
