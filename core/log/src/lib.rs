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
//! fjall store, one keyspace per topic. A store leads the log or follows it
//! (`server::Server::follow`); `server::Server::hand_over` ends the log on the leader's store
//! and makes its successor the leader, while each replica keeps following.
//!
//! A batch is one fjall write batch in one journal entry, so no crash stores part of one. A
//! replica, which may hold part of a batch, leads only from the end marker.
//!
//! # Moving the log
//!
//! The log's host binds a second endpoint under `Seed<Log>`'s key, serving admission and the log.
//! iroh authenticates the key it dials, so the log's id names the log, not a host, and the process
//! that orders appends can change without a credential changing. Naming another host first in
//! `store` moves the log, as Kafka moves a partition's leader.
//!
//! A store's mode is `server::Mode`, in its meta keyspace:
//!
//! | Mode | The store |
//! |---|---|
//! | `Leader` | Orders appends, at the log's id |
//! | `Replica` | Follows the log's id into itself without end; its host holds no seed, and reads and writes at the log's holder |
//! | `Ended` | Serves the stream to the named host only |
//!
//! Admission answers how an endpoint follows ([`Follower`]): the named host as the
//! [`Successor`](Follower::Successor), which alone reads the end marker and counts as caught up;
//! each other store host as a [`Replica`](Follower::Replica). Where a process holding the log's
//! seed starts is `daemon`'s (its `seat` module).
//!
//! The hand-over:
//!
//! 1. Converge creates the named host's store as a replica before it switches to the system
//!    carrying the log's seed. A replica named first holds the log already, so its follow is
//!    short.
//! 2. The follower folds its own store, so its `Status` for the `Declaration` naming it proves it
//!    holds that record.
//! 3. Once the log holds that `Status` (`protocol::fold::Ref::successor`), the holder ends the log
//!    on its store in the batch that stops its appends, and sends the remaining records and the
//!    end marker.
//! 4. The follower leads from the marker in the same process, at the same id and offsets, binding
//!    the log's key before it acknowledges.
//! 5. Acknowledged, the holder becomes a replica and its process ends, restarting as a replica
//!    while it is a store host and plain otherwise. Unacknowledged for [`ANSWER`], its process
//!    ends and the start rule decides again.
//! 6. Each replica's stream ends; it dials the log's id again, which the new holder answers.
//!
//! A holder keeps its system until it has handed over (`protocol::fold::Ref::next`). `diff` and
//! `deploy` refuse to move a log that answers unless both hosts have reported a `Status`.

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
/// endpoint the request arrived from.
///
/// `protocol::Admission` is the locket's; a [`watch::Receiver`] of an authorizer answers as its
/// newest value does.
///
/// # Examples
///
/// An authorizer that lets one endpoint do everything:
///
/// ```
/// use identity::EndpointId;
/// use log::{Authorizer, Follower, Topic};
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
///     fn follows(&self, _: &EndpointId) -> Option<Follower> {
///         None
///     }
/// }
/// ```
pub trait Authorizer: Send + Sync + 'static {
    /// Returns whether `principal` appends to `topic`.
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool;

    /// Returns whether `principal` reads `topic`.
    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool;

    /// Returns how `principal` follows the log, or `None` if it does not.
    fn follows(&self, principal: &EndpointId) -> Option<Follower>;
}

impl<A: Authorizer> Authorizer for watch::Receiver<A> {
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool {
        self.borrow().appends(principal, topic)
    }

    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool {
        self.borrow().reads(principal, topic)
    }

    fn follows(&self, principal: &EndpointId) -> Option<Follower> {
        self.borrow().follows(principal)
    }
}

/// How an endpoint follows the log, as the log's [`Authorizer`] answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follower {
    /// It takes the log over: it reads the end marker once the log ends on its leader, and the
    /// leader hands the log over once it has read every record.
    Successor,
    /// It keeps a copy of the log and never reads the end marker; it follows the log's next
    /// leader once its leader stops serving it.
    Replica,
}
