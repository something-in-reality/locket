//! The locket's public edge: HTTPS in to apps, over iroh to the hosts that run them.
//!
//! A [`Gateway`] runs on the host the locket's file names in `[roles] gateway`. It terminates TLS
//! on port 443 for each app's domain with a certificate it obtains by ACME (TLS-ALPN-01, answered
//! on the same port), routes each request by the name the client asked for, and forwards it as
//! HTTP/1.1 over one bidirectional iroh stream, ALPN [`ALPN`], to the first host of the app that
//! answers. Port 80 redirects to HTTPS. An [`Origin`] serves [`ALPN`] on every host: it hands a
//! request to the app at the request's host name, as [`Caller::Client`] with the client's address
//! when a host of the locket forwarded it, and as [`Caller::Endpoint`] otherwise.
//!
//! The gateway holds no state but its certificates, a cache: each domain's certificate and the
//! ACME account key in one directory, read at start; lost, they are issued again.

mod error;
mod gateway;
mod origin;
mod tls;

use std::convert::Infallible;
use std::sync::Arc;

pub use app::Caller;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full};

pub use error::{Error, Result};
pub use gateway::Gateway;
pub use origin::{Origin, app};

/// The ALPN of a request forwarded to the host that runs its app: HTTP/1.1 on one bidirectional
/// stream per request.
pub const ALPN: &[u8] = b"locket/http/0";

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
