//! A vendor's REST API, called through `wasi:http/client` with a bearer token and JSON.
//!
//! [`send`] sends a request with [`USER_AGENT`] and returns its response with the whole body.
//! [`Answer::success`] returns a response whose status is a success, and [`Error::Status`] with
//! the host's reason otherwise. Each failure is an [`Error`], whose cause is its source; it is
//! transient ([`Transient`]) if the host may later answer the same request: no response, a rate
//! limit (429), a server error (5xx), or a reason the host marks as transient.

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use locket::schema::Transient;
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

/// The `User-Agent` of every request, which some hosts require.
pub const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// A request to a vendor's API that failed, or a response that is an error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request is not a valid HTTP request: its URI or a header's value is invalid.
    #[error("invalid request to `{uri}`")]
    Invalid {
        /// The request's URI.
        uri: String,
        /// Why the request is invalid.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The component has no grant for the request's host.
    #[error("permission denied: `{host}` is not granted")]
    Denied {
        /// The host.
        host: String,
    },
    /// The host did not respond, or its response did not arrive complete.
    #[error("no response from {host}")]
    Unanswered {
        /// The host.
        host: String,
        /// The failure `wasi:http` reported.
        #[source]
        source: ErrorCode,
    },
    /// The host answered with a status that is not a success.
    #[error("{host} answered {}: {}", .status.as_u16(), .reason.message)]
    Status {
        /// The host.
        host: String,
        /// The status.
        status: StatusCode,
        /// The host's reason.
        reason: Reason,
    },
    /// The response's body is not the JSON of the expected type.
    #[error("failed to decode response from {host}")]
    Decode {
        /// The host.
        host: String,
        /// Why the body does not decode.
        #[source]
        source: serde_json::Error,
    },
}

impl Transient for Error {
    /// Returns whether the host may later answer the same request: it did not respond, it
    /// limited the rate (429), it failed (5xx), or its reason is transient.
    fn is_transient(&self) -> bool {
        match self {
            Error::Unanswered { .. } => true,
            Error::Status { status, reason, .. } => {
                reason.transient
                    || *status == StatusCode::TOO_MANY_REQUESTS
                    || status.is_server_error()
            }
            Error::Invalid { .. } | Error::Denied { .. } | Error::Decode { .. } => false,
        }
    }
}

/// Returns a `method` request to `uri` with `body` and the bearer token `token`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `uri` is not a valid URI or `token` is not a valid header
/// value.
pub fn request(
    method: Method,
    uri: &str,
    token: &str,
    body: Bytes,
) -> Result<Request<Bytes>, Error> {
    let mut request = Request::builder().method(method).uri(uri);
    if !body.is_empty() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    request
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body)
        .map_err(|source| Error::Invalid {
            uri: uri.to_owned(),
            source: source.into(),
        })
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
/// Returns [`Error::Denied`] if the component has no grant for the request's host,
/// [`Error::Invalid`] if `wasi:http` cannot carry the request, and [`Error::Unanswered`] if the
/// host does not respond.
pub async fn send(mut request: Request<Bytes>) -> Result<Answer, Error> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    request
        .headers_mut()
        .insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    let uri = request.uri().to_string();
    let request =
        http_into_wasi_request(request.map(Full::new)).map_err(|source| Error::Invalid {
            uri,
            source: source.into(),
        })?;
    let failed = |source: ErrorCode| unsent(&host, source);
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
/// did not arrive complete: [`Error::Denied`] if the component has no grant for the host, and
/// [`Error::Unanswered`] otherwise.
fn unsent(host: &str, source: ErrorCode) -> Error {
    let host = host.to_owned();
    match source {
        ErrorCode::HttpRequestDenied => Error::Denied { host },
        source => Error::Unanswered { host, source },
    }
}

impl Answer {
    /// Returns the response if its status is a success.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Status`] with the reason that `reason` reads from the response, or the
    /// start of the body if it reads none.
    pub fn success(self, reason: impl FnOnce(&Answer) -> Option<Reason>) -> Result<Answer, Error> {
        if self.status.is_success() {
            return Ok(self);
        }
        let reason = reason(&self).unwrap_or_else(|| Reason {
            message: String::from_utf8_lossy(&self.body)
                .trim()
                .chars()
                .take(200)
                .collect(),
            transient: false,
        });
        Err(Error::Status {
            host: self.host,
            status: self.status,
            reason,
        })
    }

    /// Parses the body as JSON of type `T`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] if the body is not valid JSON of type `T`.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.body).map_err(|source| Error::Decode {
            host: self.host.clone(),
            source,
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

    /// Returns the error of a response with `status` and the reason `reason`.
    fn refused(status: StatusCode, reason: Option<Reason>) -> Error {
        let refused = answered(status).success(|_| reason);
        refused.expect_err("a status that is not a success")
    }

    #[test]
    fn a_rate_limit_or_a_server_error_is_transient() {
        let statuses = [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY];
        let transient = statuses.map(|status| refused(status, None).is_transient());
        assert_eq!(transient, [true, true]);
    }

    #[test]
    fn a_client_error_is_not_transient() {
        let refused = refused(StatusCode::FORBIDDEN, None);
        assert_matches!(&refused, Error::Status { status, .. } if *status == StatusCode::FORBIDDEN);
        assert!(!refused.is_transient());
    }

    #[test]
    fn a_client_error_the_host_marks_transient_is_transient() {
        let reason = Reason {
            message: "slow down".to_owned(),
            transient: true,
        };
        assert!(refused(StatusCode::FORBIDDEN, Some(reason)).is_transient());
    }

    #[test]
    fn an_error_without_a_reason_reads_as_the_start_of_its_body() {
        let refused = refused(StatusCode::BAD_REQUEST, None);
        assert_matches!(refused, Error::Status { reason, .. } if reason.message == "{}");
    }

    #[test]
    fn a_body_of_another_type_does_not_decode() {
        let decoded = answered(StatusCode::OK).json::<Vec<u8>>();
        assert_matches!(decoded, Err(Error::Decode { .. }));
    }
}
