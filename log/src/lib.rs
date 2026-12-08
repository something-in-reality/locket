//! The log: one ordered record of events, replicated across the store hosts.
//!
//! An [`Event`] is on a [`Topic`] at an [`Offset`], one sequence across every topic, with a key,
//! stamped with its author and the log's time. A key's newest event is its value, and a removal
//! is an event. An event published with no key is the event of the empty key.
//!
//! A [`Server`] runs on each store host: a node of the log's Raft, whose state machine is the
//! host's events in fjall. Every request goes to the leader, which proposes each append as one
//! entry and confirms each read with a quorum. A [`Log`] is the log as any host uses it: it asks
//! the leader through [`Peers`], and the leader admits each request by [`Admit`].
//!
//! The log knows nothing of the kernel, of WIT, of the declaration, or of what an event holds.

mod client;
mod consensus;
mod entries;
mod error;
mod event;
mod machine;
#[cfg(feature = "native")]
pub mod native;
mod network;
mod server;
mod wire;

use std::io;

use locket::Topic;

pub use crate::client::Log;
pub use crate::error::{Error, Result};
pub use crate::event::{Configuration, Event, Offset, Put, When};
pub use crate::server::Server;

/// How the log on one host reaches the log on a store host.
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

/// Whether the component `author` on `host` appends to or reads `topic`.
pub trait Admit: Send + Sync + 'static {
    /// Returns whether `author` on `host` appends to `topic`.
    fn appends(&self, host: &str, author: &str, topic: &Topic) -> bool;

    /// Returns whether `author` on `host` reads `topic`.
    fn reads(&self, host: &str, author: &str, topic: &Topic) -> bool;
}
