//! Networking between kernels: an [`Endpoint`] on iroh or in memory.
//!
//! An endpoint sends a [`Message`] to a peer identified by its [`EndpointId`](identity::EndpointId): a value's bytes
//! and a list of streams, whose response is also a message ([`Endpoint::call`]). The endpoint
//! returns each arriving message as an [`Incoming`], with the peer that sent it and where its
//! response goes ([`Endpoint::accept`]). Only members are
//! accepted, that is, peers the endpoint's owner has configured it to accept
//! ([`Endpoint::admit`], [`Members`]). A connection from any other peer is rejected.
//!
//! `net` does not interpret a message's value: its bytes are the bytes the sender provided. Each
//! stream of a message ends with the [`schema::Error`] its writer ended it with, or with a
//! transport failure converted to one ([`Message`]).
//!
//! Every stream between two endpoints is a sequence of frames, each its length in four bytes,
//! big-endian, then at most [`FRAME`] bytes. A protocol that sends values as the bytes of a
//! stream frames them the same way ([`framed`], [`unframed`]).
//!
//! A program of a host sends a message to its kernel over a connection of bytes, and it is answered
//! alike ([`local`]).
//!
//! # Examples
//!
//! Binding a host's endpoint on the UDP port its firewall opens:
//!
//! ```no_run
//! use identity::{Credential, Host};
//!
//! # async fn bind(credential: Credential<Host>, port: u16) -> net::Result<()> {
//! let endpoint = net::Endpoint::builder(credential.seed().endpoint_key())
//!     .relay(credential.relay().cloned())
//!     .port(Some(port))
//!     .bind()
//!     .await?;
//! # Ok(())
//! # }
//! ```

mod endpoint;
mod error;
mod frame;
#[cfg(fuzzing)]
pub mod fuzz;
mod iroh;
pub mod local;
mod memory;
mod message;

pub use endpoint::{Builder, Endpoint, Incoming, Members, Responder};
pub use error::{Error, Result};
pub use frame::{FRAME, framed, unframed};
#[cfg(feature = "test-utils")]
pub use iroh::Loopback;
pub use memory::Network;
pub use message::{Message, Pipe};
