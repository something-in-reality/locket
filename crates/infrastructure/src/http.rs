//! A vendor's REST API, called with a bearer token and JSON through `locket::http`.
//!
//! An error response that the host may later resolve, which is a rate limit (429), a server
//! error (5xx), or an error the response body marks as transient, becomes [`Error::Retry`]. Any
//! other error response becomes [`Error::Reject`], with the host's reason ([`Answer::success`]).

use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode, header};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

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

/// Sends `request` with [`locket::http::send`] and returns the response, with the request's host.
///
/// # Errors
///
/// As [`locket::http::send`].
pub async fn send(request: Request<Bytes>) -> Result<Answer> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    let (parts, body) = locket::http::send(request).await?.into_parts();
    Ok(Answer {
        host,
        status: parts.status,
        headers: parts.headers,
        body,
    })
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
