//! Networking between kernels: an [`Endpoint`] on iroh or in memory.
//!
//! An endpoint sends two kinds of traffic to a peer identified by its [`EndpointId`]. The first
//! is a [`Message`], which contains a value's bytes and a list of streams, and whose response is
//! also a message ([`Endpoint::call`]). The second is a [`BiStream`] of another protocol,
//! identified by its ALPN ([`Endpoint::open`]). The endpoint returns each arriving message, and
//! each arriving stream of a protocol listed by its builder ([`Builder::alpns`]), as an
//! [`Incoming`] together with the peer that sent it ([`Endpoint::accept`]). Only members are
//! accepted, that is, peers the endpoint's owner has configured it to accept
//! ([`Endpoint::admit`], [`Members`]). A connection from any other peer is rejected.
//!
//! `net` does not interpret a message's value: its bytes are the bytes the sender provided. Each
//! stream of a message ends with the [`schema::Error`] its writer ended it with, or with a
//! transport failure converted to one ([`Message`]).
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
