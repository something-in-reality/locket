//! The locket's public edge: HTTPS in to apps and TCP in to services, over iroh to the hosts that
//! run them.
//!
//! A [`Gateway`] runs on the host the locket's file names in `[roles] gateway`. It terminates TLS
//! on port 443 for each app's domain with a certificate it obtains by ACME (TLS-ALPN-01, answered
//! on the same port), routes each request by the name the client asked for, and forwards it as
//! HTTP/1.1 over one bidirectional iroh stream, ALPN [`ALPN`], to the first host of the app that
//! answers. Port 80 redirects to HTTPS. An [`Origin`] serves [`ALPN`] on every host: it hands a
//! request to the app at the request's host name, as [`Caller::Client`] with the client's address
//! when a host of the locket forwarded it, and as [`Caller::Endpoint`] otherwise.
//!
//! The gateway also serves each host's listeners, `locket.listeners`, on the gateway's port each
//! names: a connection to a port whose listeners open with TLS goes to the listener its
//! ClientHello names, on port 443 when that name is no app's, and to a port's one listener
//! otherwise. It reaches the service on its host's loopback address, through [`Listeners`] over
//! [`TCP_ALPN`] when the host is another, with a PROXY protocol version 2 header first, which
//! names the client, the gateway's port and, as `PP2_TYPE_AUTHORITY`, the listener's name.
//!
//! The gateway holds no state but its certificates, a cache: each domain's certificate and the
//! ACME account key in one directory, read at start; lost, they are issued again.

mod error;
mod gateway;
mod origin;
mod tcp;
mod tls;

use std::convert::Infallible;
use std::sync::Arc;

pub use app::Caller;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full};
use identity::EndpointId;

pub use error::{Error, Result};
pub use gateway::Gateway;
pub use origin::{Origin, app};
pub use tcp::Listeners;

/// The ALPN of a request forwarded to the host that runs its app: HTTP/1.1 on one bidirectional
/// stream per request.
pub const ALPN: &[u8] = b"locket/http/0";

/// The ALPN of a TCP connection the gateway forwards to a listener of another host: one
/// bidirectional stream per connection, opening with its PROXY protocol version 2 header.
pub const TCP_ALPN: &[u8] = b"locket/tcp/0";

/// Whether an endpoint may name the client it forwards: a host of the locket.
type Trusted = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;

/// An error of a body this crate streams, its source's.
pub type BodyError = Box<dyn std::error::Error + Send + Sync>;

/// A body as the gateway and an origin stream it.
pub type Body = UnsyncBoxBody<Bytes, BodyError>;

/// What answers a request at the host that runs its app, given its caller.
pub type Handler = Arc<
    dyn Fn(http::Request<hyper::body::Incoming>, Caller) -> BoxFuture<'static, http::Response<Body>>
        + Send
        + Sync,
>;

/// Returns `body` as a [`Body`].
fn boxed<B>(body: B) -> Body
where
    B: http_body_util::BodyExt<Data = Bytes> + Send + 'static,
    B::Error: Into<BodyError>,
{
    body.map_err(Into::into).boxed_unsync()
}

/// Returns a response of `status` whose body is `text`, one line.
fn answer(status: http::StatusCode, text: String) -> http::Response<Body> {
    let body = Full::new(Bytes::from(text)).map_err(|never: Infallible| match never {});
    let mut response = http::Response::new(body.boxed_unsync());
    *response.status_mut() = status;
    response
}

#[cfg(test)]
mod tests;
