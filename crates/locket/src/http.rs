//! Requests through `wasi:http/client` to the hosts that the component has grants for.
//!
//! [`send`] sends a request with [`USER_AGENT`] and returns its response with the whole body. If
//! `wasi:http` does not send a request, the request is rejected if the component has no grant for
//! its host, and should be sent again otherwise.

use ::http::{HeaderValue, Request, Response, header};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use schema::{Error, Result};

/// The `User-Agent` of every request, which some hosts require.
pub const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// Sends `request` with [`USER_AGENT`], and returns the response with its whole body.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the component has no grant for the request's host or the request
/// is invalid, and [`Error::Retry`] if the host does not respond.
pub async fn send(mut request: Request<Bytes>) -> Result<Response<Bytes>> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    request
        .headers_mut()
        .insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    let failed = |code: ErrorCode| unsent(&host, &code);
    let request = http_into_wasi_request(request.map(Full::new))
        .map_err(|code| Error::Reject(format!("invalid request to {host}: {code:?}")))?;
    let response = wasip3::http::client::send(request).await.map_err(failed)?;
    let response = http_from_wasi_response(response).map_err(failed)?;
    let (parts, body) = response.into_parts();
    let body = body.collect().await.map_err(failed)?.to_bytes();
    Ok(Response::from_parts(parts, body))
}

/// Returns the error for a request to `host` that `wasi:http` did not send, or whose response
/// did not arrive complete: [`Error::Reject`] if the component has no grant for the host, and
/// [`Error::Retry`] otherwise.
fn unsent(host: &str, code: &ErrorCode) -> Error {
    match code {
        ErrorCode::HttpRequestDenied => {
            Error::Reject(format!("permission denied: `{host}` is not granted"))
        }
        code => Error::Retry(format!("no response from {host}: {code:?}")),
    }
}
