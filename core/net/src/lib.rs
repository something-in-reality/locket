//! Networking between kernels: an [`Endpoint`], on iroh or in memory, sends a [`Message`] to a peer
//! and returns each that arrives from its members ([`Members`]). A program of a host reaches its
//! kernel over a connection of bytes ([`local`]). [`schema::wire`] says how a message crosses the
//! wire.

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
