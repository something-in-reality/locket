//! [`Read`], what a component read from the internet, as the kernel passes it to
//! [`Builder::reads`](crate::Builder::reads).

use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, StatusCode, Uri};
use http_body_util::{BodyExt as _, Full};
use schema::Name;
use wasmtime_wasi_http::Error;

use crate::web::HttpResponse;

/// The internet's response to a component's `GET` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    /// The component that sent the request.
    pub component: Name,
    /// What it asked for.
    pub uri: Uri,
    /// The status of the response.
    pub status: StatusCode,
    /// The whole body of the response.
    pub body: Bytes,
}

/// What a kernel passes each [`Read`] to.
#[derive(Clone)]
pub(crate) struct Reads(pub(crate) Arc<dyn Fn(Read) + Send + Sync>);

impl fmt::Debug for Reads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reads").finish_non_exhaustive()
    }
}

impl Reads {
    /// Returns `response`, the response to the `method` request of `component` for `uri`, with its
    /// body read whole and passed on if `method` is `GET`.
    ///
    /// # Errors
    ///
    /// Returns the error of a body that ends early.
    pub(crate) async fn seen(
        &self,
        component: &Name,
        (method, uri): (Method, Uri),
        response: HttpResponse,
    ) -> Result<HttpResponse, Error> {
        if method != Method::GET {
            return Ok(response);
        }
        let (parts, body) = response.into_parts();
        let body = body.collect().await?.to_bytes();
        (self.0)(Read {
            component: component.clone(),
            uri,
            status: parts.status,
            body: body.clone(),
        });
        let body = Full::new(body).map_err(|never| match never {});
        Ok(HttpResponse::from_parts(parts, body.boxed_unsync()))
    }
}
