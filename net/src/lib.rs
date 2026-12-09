//! Hosts joined: an [`Endpoint`] on iroh, or in memory, between kernels.
//!
//! An endpoint carries two things to a peer, each named by the peer's [`EndpointId`]: a
//! [`Message`], its bytes and its streams, whose answer is a message
//! ([`Endpoint::call`]); and a [`Stream`] of another protocol, named by its ALPN
//! ([`Endpoint::open`]). It hands each that arrives to its [`Handler`] ([`Endpoint::serve`]): a
//! message from any peer, and a protocol's stream from a peer the handler answers is a member.
//!
//! `net` does not know what a message holds: its bytes, and how a stream among them ends with
//! an error ([`Error::Ended`]), are the bytes the sender gave.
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

use futures::future::BoxFuture;
use identity::EndpointId;

mod endpoint;
mod error;
mod iroh;
#[cfg(feature = "test-utils")]
mod memory;
mod message;

pub use endpoint::{Builder, Endpoint};
pub use error::{Error, Result};
#[cfg(feature = "test-utils")]
pub use iroh::Loopback;
#[cfg(feature = "test-utils")]
pub use memory::Network;
pub use message::{Message, Pipe, Stream};

/// What an endpoint hands each message and each protocol's stream that arrives.
pub trait Handler: Send + Sync + 'static {
    /// Returns the ALPN of each protocol beside messages whose streams it is handed.
    fn alpns(&self) -> &'static [&'static [u8]];

    /// Answers `message` from `peer`.
    fn call(&self, peer: EndpointId, message: Message) -> BoxFuture<'static, Message>;

    /// Returns whether `peer` is a member, whose streams of a protocol it is handed.
    fn member(&self, peer: EndpointId) -> bool;

    /// Serves `stream`, one stream of the protocol `alpn` that `peer`, a member, opened.
    fn open(&self, peer: EndpointId, alpn: &[u8], stream: Stream) -> BoxFuture<'static, ()>;
}
