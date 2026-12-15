//! A vendor's REST API, called through `wasi:http/client` with a bearer token and JSON.
//!
//! [`send`] sends a request with [`USER_AGENT`] and returns its response with the whole body. If
//! `wasi:http` does not send a request, the request is rejected if the component has no grant for
//! its host, and should be sent again otherwise.
//!
//! An error response that the host may later resolve, which is a rate limit (429), a server
//! error (5xx), or an error the response body marks as transient, becomes [`Error::Retry`]. Any
//! other error response becomes [`Error::Reject`], with the host's reason ([`Answer::success`]).

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

/// The `User-Agent` of every request, which some hosts require.
pub const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// Returns a `method` request to `uri` with `body` and the bearer token `token`.
///
/// # Errors
///
/// [`Error::Reject`] if `uri` is not a valid URI or `token` is not a valid header value.
pub fn request(method: Method, uri: &str, token: &str, body: Bytes) -> Result<Request<Bytes>> {
    let mut request = Request::builder().method(method).uri(uri);
    if !body.is_empty() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    request
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body)
        .map_err(|_| Error::Reject(format!("invalid request to `{uri}`")))
}

/// Returns `value` as a JSON body.
///
/// # Panics
///
/// Panics if `T` does not serialize to JSON. A request body always does.
pub fn json<T: Serialize + ?Sized>(value: &T) -> Bytes {
    serde_json::to_vec(value)
        .expect("a request's body serializes to JSON")
        .into()
}

/// A response from a host: its status, headers and body, and the host that sent it.
#[derive(Debug, Clone)]
pub struct Answer {
    /// The host the request was sent to.
    pub host: String,
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The whole body.
    pub body: Bytes,
}

/// The content of a host's error response: the reason, and whether the error is transient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    /// The host's message.
    pub message: String,
    /// Whether the host says to send the request again later.
    pub transient: bool,
}

/// Sends `request` with [`USER_AGENT`], and returns the response with its whole body and the
/// request's host.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the component has no grant for the request's host or the request
/// is invalid, and [`Error::Retry`] if the host does not respond.
pub async fn send(mut request: Request<Bytes>) -> Result<Answer> {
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
    Ok(Answer {
        host,
        status: parts.status,
        headers: parts.headers,
        body,
    })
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

impl Answer {
    /// Returns the response if its status is a success.
    ///
    /// # Errors
    ///
    /// Returns the error that corresponds to the status, with the reason that `reason` parses
    /// from the body, or the start of the body if it parses none. The error is [`Error::Retry`]
    /// for a rate limit, a server error, or a transient reason, and [`Error::Reject`] otherwise.
    pub fn success(self, reason: impl FnOnce(&[u8]) -> Option<Reason>) -> Result<Answer> {
        if self.status.is_success() {
            return Ok(self);
        }
        let reason = reason(&self.body).unwrap_or_else(|| Reason {
            message: String::from_utf8_lossy(&self.body)
                .trim()
                .chars()
                .take(200)
                .collect(),
            transient: false,
        });
        let text = format!(
            "{} answered {}: {}",
            self.host,
            self.status.as_u16(),
            reason.message
        );
        let status = self.status;
        if reason.transient || status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            Err(Error::Retry(text))
        } else {
            Err(Error::Reject(text))
        }
    }

    /// Parses the body as JSON of type `T`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the body is not valid JSON of type `T`.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|error| {
            Error::Reject(format!(
                "failed to decode response from {}: {error}",
                self.host
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    /// Returns the response with `status` and an empty JSON object as its body.
    fn answered(status: StatusCode) -> Answer {
        Answer {
            host: "api.example.org".to_owned(),
            status,
            headers: HeaderMap::new(),
            body: Bytes::from_static(b"{}"),
        }
    }

    #[test]
    fn a_rate_limit_or_a_server_error_is_retried_and_another_error_rejected() {
        let retried = [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY];
        for status in retried {
            assert_matches!(answered(status).success(|_| None), Err(Error::Retry(_)));
        }
        let rejected = answered(StatusCode::FORBIDDEN).success(|_| None);
        assert_matches!(rejected, Err(Error::Reject(_)));
    }
}
