//! The crate's one refusal: the endpoint that did not bind, the peer that did
//! not answer, and the alpn two handlers claim.

use identity::EndpointId;
use iroh::endpoint::{BindError, ConnectError, InvalidSocketAddr};

/// The result of a `mesh` verb.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `mesh` refuses.
///
/// Binding and dialling fail in iroh's ways and forward them; the handler
/// table is this crate's own.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The address the endpoint binds is not one.
    #[error(transparent)]
    Address(#[from] InvalidSocketAddr),
    /// The endpoint did not bind.
    #[error(transparent)]
    Bind(#[from] BindError),
    /// The peer did not answer.
    #[error("dialing {}", id.fmt_short())]
    Dial {
        /// The peer that was dialled.
        id: EndpointId,
        /// What the connect failed with.
        source: ConnectError,
    },
    /// Two handlers claim one alpn.
    #[error("expected one handler per alpn, found two claiming `{alpn}`")]
    Alpn {
        /// The alpn both handlers claim, decoded lossily.
        alpn: String,
    },
}
