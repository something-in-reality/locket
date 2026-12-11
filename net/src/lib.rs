//! Hosts joined: an [`Endpoint`] on iroh, or in memory, between kernels.
//!
//! An endpoint carries two things to a peer, each named by the peer's [`EndpointId`]: a
//! [`Message`], its value's bytes and its streams, whose answer is a message
//! ([`Endpoint::call`]); and a [`BiStream`] of another protocol, named by its ALPN
//! ([`Endpoint::open`]). It hands over each that arrives, with the peer it is from, as an
//! [`Incoming`] ([`Endpoint::accept`]): a message, and a stream of each protocol its builder
//! names ([`Builder::alpns`]), each from a member alone: a peer its owner states it accepts
//! ([`Endpoint::admit`], [`Members`]). Any other peer's connection is refused.
//!
//! `net` does not know what a message's value holds: its bytes are the bytes the sender gave. A
//! stream among them ends with the [`schema::Error`] its writer ended it with, or with the
//! transport's failure as one ([`Message`]).
//!
//! # Examples
//!
//! A host's endpoint, on the UDP port its firewall opens:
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
mod iroh;
#[cfg(feature = "test-utils")]
mod memory;
mod message;

pub use endpoint::{Builder, Endpoint, Incoming, Members};
pub use error::{Error, Result};
#[cfg(feature = "test-utils")]
pub use iroh::Loopback;
#[cfg(feature = "test-utils")]
pub use memory::Network;
pub use message::{BiStream, Message};
