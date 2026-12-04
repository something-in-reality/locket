//! One totally ordered store of records on one host, reached over iroh.
//!
//! Each record sits on one topic at an [`Offset`] of one sequence across every topic. The log
//! stamps each [`Record`] with its author, the endpoint that appended it, and the log's time,
//! which never decreases from one offset to the next. A [`Topic`] is a path of names. A topic's
//! records are of one format: a [`Payload`] names its own topic, a topic named at run time takes
//! any `identity::Format` ([`Batch::put_on`], [`Log::fold_on`]), and every topic but the core's
//! holds [`Entry`]s, which [`Log::table`] folds into a [`Table`].
//!
//! The log is written one way and a topic read one way:
//!
//! - [`Writer::commit`] stores a [`Batch`] of records of any topics at least once, every record or
//!   none, at consecutive offsets it returns; each record may be conditional on its topic's newest
//!   record ([`Batch::put_after`]), held to the log as it stood before the batch, as etcd's `Txn`
//!   compares.
//! - [`Log::fold`] folds a topic's records into a value from its first record and keeps the value
//!   current. A fold skips and logs a record this build cannot read, so one record ends no reader;
//!   a fold of [`Undecoded`] payloads holds every record.
//!
//! Every wait for the log's answer is bounded, by [`ANSWER`] unless [`Log::timeout`] sets
//! otherwise.
//!
//! The server asks an [`Authorizer`], as Kafka's broker asks its own, for each request as it
//! arrives: whether its principal appends to each record's topic, reads the topic it subscribes
//! to, and follows the log. A refused request is answered [`Error::Refused`], and a request
//! the log's endpoint refuses fails at once, [`Error::Net`] of [`net::Error::Refused`].
//!
//! The `server` feature serves the log: `server::Server` is an iroh protocol handler over a
//! fjall store, one keyspace per topic. A batch is one fjall write batch in one journal entry, so
//! no crash stores part of one.
//!
//! # Store hosts
//!
//! The log has no key of its own: each store host serves it at its own endpoint
//! (`server::Server`). One store leads the log and takes appends; the others are replicas, which
//! follow a store into themselves and serve reads (`server::Role`). A client dials the first
//! store host it knows, and a store that takes no append names the leader it knows ([`Log`]). So
//! a principal finds the log while one store host it knows serves it: one whose known store hosts
//! have all left the log while it was away finds none, until its credential is placed again.
//!
//! The leader is the store host the log's newest record naming one names
//! ([`Authorizer::leader`]), as Kafka moves a partition's leader:
//!
//! - The record naming another leader is the last the leader takes, stored in the batch that
//!   stops its appends; it refuses a batch holding one before its last record. It then follows
//!   the leader named.
//! - A replica that holds that record leads from the record after it, having read it from the
//!   former leader's own stream. It decides from records it reads once it holds every record
//!   the store it follows held when it followed, so a replica that follows again from the first
//!   offset leads on the log's newest naming alone.
//! - A store that starts as the leader, or holding a record naming its host, asks the other
//!   store hosts first, and follows one that holds a later record naming a leader.

mod client;
mod error;
mod offset;
mod protocol;
mod record;
#[cfg(feature = "server")]
pub mod server;
mod table;
mod topic;

use identity::EndpointId;
use tokio::sync::watch;

pub use client::{Batch, Log, Writer};
pub use error::{Error, Result};
pub use net::ANSWER;
pub use offset::Offset;
pub use record::{Payload, Record, Undecoded};
pub use table::{Entry, Table};
pub use topic::{MAX_TOPIC, Prefix, Topic};

/// The ALPN the log's protocol runs on.
pub const ALPN: net::Alpn = net::Alpn::from_static("locket/log/1");

/// Who may do what on the log, as the log's server asks it of each request's principal, the
/// endpoint the request arrived from, and which endpoint a record names to lead the log.
///
/// `control::Admission` is the locket's; a [`watch::Receiver`] of an authorizer answers as its
/// newest value does.
///
/// # Examples
///
/// An authorizer that lets one endpoint do everything and never moves the log:
///
/// ```
/// use identity::EndpointId;
/// use log::{Authorizer, Topic};
///
/// struct Owner(EndpointId);
///
/// impl Authorizer for Owner {
///     fn appends(&self, principal: &EndpointId, _: &Topic) -> bool {
///         *principal == self.0
///     }
///
///     fn reads(&self, principal: &EndpointId, _: &Topic) -> bool {
///         *principal == self.0
///     }
///
///     fn follows(&self, _: &EndpointId) -> bool {
///         false
///     }
///
///     fn leader(&self, _: &Topic, _: &[u8]) -> Option<EndpointId> {
///         None
///     }
/// }
/// ```
pub trait Authorizer: Send + Sync + 'static {
    /// Returns whether `principal` appends to `topic`.
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool;

    /// Returns whether `principal` reads `topic`.
    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool;

    /// Returns whether `principal` follows the log: keeps a copy of it, and leads it once a
    /// record names it.
    fn follows(&self, principal: &EndpointId) -> bool;

    /// Returns the endpoint `payload`, a record of `topic`, names to lead the log after it, if it
    /// names one.
    fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId>;
}

impl<A: Authorizer> Authorizer for watch::Receiver<A> {
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool {
        self.borrow().appends(principal, topic)
    }

    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool {
        self.borrow().reads(principal, topic)
    }

    fn follows(&self, principal: &EndpointId) -> bool {
        self.borrow().follows(principal)
    }

    fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId> {
        self.borrow().leader(topic, payload)
    }
}
