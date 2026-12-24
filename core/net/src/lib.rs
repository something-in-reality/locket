//! A call from a caller to the program that answers it: to the kernel of another host over iroh
//! ([`Endpoint`]), or from a program of a host to its own kernel over a Unix socket ([`local`]).
//!
//! A call is one two-way stream of bytes, whose format is [`schema::wire`]'s: the request goes one
//! way and the answer the other, each a [`Message`]. Once either side lets go of the stream the
//! call is over, so a caller that goes away ends what was answering it. `net` makes a call once,
//! and leaves it to its caller to make it again. [`Network`] is a network in memory, which carries
//! the same streams.

mod call;
mod endpoint;
mod error;
mod frame;
mod iroh;
pub mod local;
mod message;
mod network;

pub use endpoint::{Endpoint, Handler};
pub use error::{Error, Result};
pub use message::{Body, Message, body_of, items_of};
pub use network::Network;
