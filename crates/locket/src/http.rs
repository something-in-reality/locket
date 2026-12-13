//! Requests through `wasi:http/client`, to the hosts the component is granted.
//!
//! [`send`] sends a request with [`USER_AGENT`] and returns its response with the whole body. A
//! request `wasi:http` does not send is refused where its host is not granted, and is to be sent
//! again otherwise.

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
/// [`Error::Reject`] where its host is not granted or it cannot be sent as it is, and
/// [`Error::Retry`] where the host does not answer.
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

/// Returns the error of a request to `host` that `wasi:http` did not send, or whose response did
/// not arrive whole: refused where the host is not granted, and to be sent again otherwise.
fn unsent(host: &str, code: &ErrorCode) -> Error {
    match code {
        ErrorCode::HttpRequestDenied => {
            Error::Reject(format!("permission denied: `{host}` is not granted"))
        }
        code => Error::Retry(format!("no response from {host}: {code:?}")),
    }
}
