//! Calls between hosts, and from a program of a host to its kernel.
//!
//! The kernels call each other over iroh, through an [`Endpoint`]. A program calls the kernel of
//! its own host over a Unix socket ([`local`]). [`Network`] joins endpoints in memory, for tests.
//!
//! A call is one two-way stream of bytes in the format of [`schema::wire`]. The request goes one
//! way and the answer the other, each a [`Message`]: a value, and a [`Body`] of any length. The
//! answer may begin, and end, before the request has ended.
//!
//! # Ends
//!
//! A body that was cut short ends with an error, never as one that is whole. A caller that drops
//! its call ends what answers it, also while its request is unread.
//!
//! # Failures
//!
//! A call is made once. [`Error::Lost`] says that it may have been handled, and whether to make it
//! again is up to the caller.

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
