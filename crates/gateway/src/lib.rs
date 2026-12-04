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
//! A request to an app the gateway's own host runs is handed to its origin in process. The
//! forwarded request carries `Forwarded: for="<client>"`, which an origin believes from a host of
//! the locket alone.
//!
//! The gateway also serves each host's listeners, `locket.listeners`, on the gateway's port each
//! names: a connection to a port whose listeners open with TLS goes to the listener its
//! ClientHello names, on port 443 when that name is no app's, and to a port's one listener
//! otherwise. It reaches the service on its host's loopback address, through [`Listeners`] over
//! [`TCP_ALPN`] when the host is another, with a PROXY protocol version 2 header first, which
//! names the client, the gateway's port and, as `PP2_TYPE_AUTHORITY`, the listener's name. The
//! service trusts the header from 127.0.0.1.
//!
//! The gateway holds no state but its certificates, a cache: each domain's certificate and the
//! ACME account key in one directory, read at start; lost, they are issued again.
//!
//! # In a locket
//!
//! `[roles] gateway` names the host; `declaration::Role::Gateway`'s definition states what it
//! does, requires, enables and when it is needed. The role reaches no record or wire:
//!
//! 1. `build::configuration::process` renders the gateway's `protocol::process::Gateway`, each
//!    host's id by name and each app's domain with the app and its hosts, into the gateway's
//!    closure.
//! 2. `crates/build/nix/modules/nixos/gateway.nix` adds every host's `locket.listeners`, read
//!    through `lib.compose`'s `systems`; opens 80, 443 and each listener's port, which no other
//!    module opens; and adds each domain and listener name to `locket.names`, so the cloud
//!    firewall rule and the address records derive as any host's.
//! 3. Given that configuration, the host's process serves a [`Gateway`] on each port.
//!
//! Evaluation refuses a port two services claim unless each opens with TLS under a name of its
//! own, a listener name that is an app's domain, and a listener in a locket with no gateway: 80 is
//! the gateway's, and 443 its apps' too.

mod error;
mod gateway;
mod origin;
mod tcp;
#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils;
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
pub use origin::{Origin, app, unloaded};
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

/// Returns the domain `request` names, without a port: its URI's host when the request target is
/// in absolute form, which RFC 9112 makes the target's host over `Host`, and else its `Host`
/// header's.
fn domain<B>(request: &http::Request<B>) -> Option<&str> {
    request.uri().host().or_else(|| {
        let host = request.headers().get(http::header::HOST)?.to_str().ok()?;
        host.split(':').next()
    })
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
