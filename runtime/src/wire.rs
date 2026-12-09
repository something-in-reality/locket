//! [`Wire`]: what a kernel needs of the network that joins it to the others.
//!
//! The wire carries a [`Request`] with its [`Message`], whose response is a message, and names
//! the peer each arrives from.

use std::fmt;
use std::sync::Weak;

use futures::future::BoxFuture;
use identity::EndpointId;
use schema::{Error, Name, Result};
use serde::{Deserialize, Serialize};

use crate::Message;
use crate::inner::Inner;

/// Joins a kernel to the others.
pub trait Wire: Send + Sync + 'static {
    /// Returns this kernel's endpoint id.
    fn id(&self) -> EndpointId;

    /// Hands each request that arrives to `inbound`.
    fn listen(&self, inbound: Inbound);

    /// Sends `request`, whose values and streams are `message`, to the kernel `peer`, and returns
    /// the response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the peer is unreachable or the connection is cut, and the
    /// peer's error otherwise.
    fn call(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>>;
}

/// The head of a request between kernels: who sends it, and what of the target it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The component that sends it, of the sending kernel.
    pub sender: Name,
    /// The component it is for.
    pub target: Name,
    /// The interface of the target's it calls, as a world names it.
    pub interface: String,
    /// The function of the interface it calls.
    pub function: String,
}

/// Where a wire hands what arrives: the kernel that listens.
#[derive(Clone)]
pub struct Inbound(pub(crate) Weak<Inner>);

impl fmt::Debug for Inbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inbound").finish_non_exhaustive()
    }
}

impl Inbound {
    /// Delivers `request` from `peer`, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration does not admit it, and the target's error
    /// otherwise.
    pub async fn request(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> Result<Message<Vec<u8>>> {
        match self.0.upgrade() {
            Some(inner) => inner.inbound(peer, request, message).await,
            None => Err(Error::Retry("kernel stopped".into())),
        }
    }

    /// Returns whether `peer` is a member: the declaration lists its key, or its key is the
    /// locket's.
    pub fn member(&self, peer: EndpointId) -> bool {
        self.0.upgrade().is_some_and(|inner| inner.member(peer))
    }
}
