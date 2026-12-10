//! The log: one ordered record of events, replicated across the store hosts, and the native
//! component `log` that serves it.
//!
//! An [`Event`] is on a [`Topic`] at an [`Offset`], one sequence across every topic, with a key,
//! stamped with its author, a [`Principal`], and the log's time. A key's newest event is its
//! value, and a removal is an event. An event published with no key is the event of the empty
//! key.
//!
//! A [`Server`] runs on each store host: a node of the log's Raft, whose state machine is the
//! host's events in fjall. Every request goes to the leader, which proposes each append as one
//! entry and confirms each read with a quorum. A [`Log`] is the log as one principal of any
//! kernel reaches it: it asks the leader through [`Peers`], and the leader admits each request
//! by [`Admit`].
//!
//! A topic is read one way, [`Log::subscribe`]: the events it holds, then [`Item::Live`], then
//! each as it is appended. [`Log::table`] folds it to each key's newest event, kept current, and
//! [`Topic`] reads and writes one of locket's topics as its event's type.
//!
//! [`Component`] is `log` in a kernel: it follows the declaration it is told, opens the store on
//! a store host, serves `locket:keyvalue` to each importer ([`add_to_linker`]), and tells the
//! watchers of its host their topics through [`Instances`].

mod client;
mod consensus;
mod entries;
mod error;
mod event;
mod machine;
mod native;
mod network;
mod server;
mod table;
mod wire;

use std::io;

use schema::Principal;

pub use crate::client::Log;
pub use crate::error::{Error, Result};
pub use crate::event::{Configuration, Event, Offset, Put, When};
pub use crate::native::{Component, Context, Instances, View, add_to_linker, tell};
pub use crate::server::Server;
pub use crate::table::{Item, Table, Topic};

/// How the log of one kernel reaches the log on a store host.
pub trait Peers: Send + Sync + 'static {
    /// Sends `request` to the log on `host`, and returns its answer, which that host's
    /// [`Server::handle`] made.
    ///
    /// # Errors
    ///
    /// The error of a host that could not be reached, or did not answer.
    fn request(
        &self,
        host: &str,
        request: Vec<u8>,
    ) -> impl Future<Output = io::Result<Vec<u8>>> + Send;
}

/// Whether a principal appends to or reads a topic.
pub trait Admit: Send + Sync + 'static {
    /// Returns whether `author` appends to `topic`.
    fn appends(&self, author: &Principal, topic: &schema::Topic) -> bool;

    /// Returns whether `author` reads `topic`.
    fn reads(&self, author: &Principal, topic: &schema::Topic) -> bool;
}
