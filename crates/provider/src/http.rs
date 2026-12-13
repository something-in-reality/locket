//! A vendor's REST API, called with a bearer token and JSON through `locket::http`.
//!
//! An answer of an error is a refusal the host may clear, a rate limit (429), a server's error
//! (5xx) or one the host's body says is transient, answered [`Error::Retry`]; any other is
//! [`Error::Reject`], with the host's reason ([`Answer::success`]).

use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode, header};
use locket::schema::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Returns the request of `method` to `uri` with `body`, carrying the bearer token `token`.
///
/// # Errors
///
/// [`Error::Reject`] where `uri` is no URI or `token` no header's value.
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
/// Panics where `T` does not serialize to JSON, which a request's body does.
pub fn json<T: Serialize + ?Sized>(value: &T) -> Bytes {
    serde_json::to_vec(value)
        .expect("a request's body serializes to JSON")
        .into()
}

/// An answer of a host: its status, headers and body, and the host that sent it.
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

/// What a host's answer of an error says: its reason, and whether it is transient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    /// The host's message.
    pub message: String,
    /// Whether the host says to send the request again later.
    pub transient: bool,
}

/// Sends `request` by [`locket::http::send`], and returns the answer, carrying the request's
/// host.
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
    /// Returns the answer where its status is a success.
    ///
    /// # Errors
    ///
    /// The error the status stands for, with the reason `reason` reads from the body, or the
    /// body's start where it reads none: [`Error::Retry`] for a rate limit, a server's error, or
    /// a reason that is transient, and [`Error::Reject`] for any other.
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

    /// Returns the body as the JSON of `T`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the body is not.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|error| {
            Error::Reject(format!(
                "failed to decode response from {}: {error}",
                self.host
            ))
        })
    }
}
