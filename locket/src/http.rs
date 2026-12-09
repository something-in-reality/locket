//! Requests through `wasi:http/client`, to the hosts the component is granted.
//!
//! A request `wasi:http` does not send is refused where its host is not granted, and is to be
//! sent again otherwise ([`unsent`]). An answer of an error is a refusal the host may clear, a
//! rate limit (429), a server's error (5xx) or one the host's body says is transient, answered
//! [`Error::Retry`]; any other is [`Error::Reject`], with the host's reason ([`Answer::success`]).

use ::http::{HeaderMap, Request, StatusCode};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use schema::{Error, Result};

/// The `User-Agent` of every request, which some hosts require.
pub const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// Returns the request of `method` to `uri` with `body`, carrying the bearer token `token`.
///
/// # Errors
///
/// [`Error::Reject`] where `uri` is no URI or `token` no header's value.
pub fn request(
    method: ::http::Method,
    uri: &str,
    token: &str,
    body: Bytes,
) -> Result<Request<Bytes>> {
    let mut request = Request::builder().method(method).uri(uri);
    if !body.is_empty() {
        request = request.header(::http::header::CONTENT_TYPE, "application/json");
    }
    request
        .header(::http::header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body)
        .map_err(|_| Error::Reject(format!("invalid request of `{uri}`")))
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

/// Sends `request` and returns the answer, its body read whole.
///
/// # Errors
///
/// [`Error::Reject`] where `request` cannot be sent as it is or its host is not granted, and
/// [`Error::Retry`] where the host does not answer.
pub async fn send(mut request: Request<Bytes>) -> Result<Answer> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    let agent = ::http::HeaderValue::from_static(USER_AGENT);
    request
        .headers_mut()
        .insert(::http::header::USER_AGENT, agent);
    let failed = |code: ErrorCode| unsent(&host, &code);
    let request = http_into_wasi_request(request.map(Full::new))
        .map_err(|code| Error::Reject(format!("invalid request of {host}: {code:?}")))?;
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

/// Returns the error of a request to `host` that `wasi:http` did not send, or whose answer did
/// not arrive whole: refused where the host is not granted, and to be sent again otherwise.
pub fn unsent(host: &str, code: &ErrorCode) -> Error {
    match code {
        ErrorCode::HttpRequestDenied => Error::Reject(format!("`{host}` is not granted")),
        code => Error::Retry(format!("{host} did not answer: {code:?}")),
    }
}

/// Returns `value` as a JSON body.
pub fn json<T: Serialize + ?Sized>(value: &T) -> Bytes {
    serde_json::to_vec(value)
        .expect("a request's body serializes to JSON")
        .into()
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
        serde_json::from_slice(&self.body)
            .map_err(|error| Error::Reject(format!("undecodable answer of {}: {error}", self.host)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, body: &'static str) -> Answer {
        Answer {
            host: "api.example.org".into(),
            status: StatusCode::from_u16(status).expect("a status"),
            headers: HeaderMap::new(),
            body: Bytes::from_static(body.as_bytes()),
        }
    }

    fn said(message: &str, transient: bool) -> Option<Reason> {
        Some(Reason {
            message: message.into(),
            transient,
        })
    }

    // A success is the answer; a server's error, a rate limit or a transient reason is retried,
    // and any other status refused, with the reason read from the body or else the body.
    #[test]
    fn a_status_is_an_error_of_its_kind() {
        assert!(answer(200, "{}").success(|_| None).is_ok());
        assert_eq!(
            answer(503, "busy").success(|_| None).map(drop),
            Err(Error::Retry("api.example.org answered 503: busy".into()))
        );
        assert_eq!(
            answer(429, "")
                .success(|_| said("slow down", false))
                .map(drop),
            Err(Error::Retry(
                "api.example.org answered 429: slow down".into()
            ))
        );
        assert!(matches!(
            answer(403, "").success(|_| said("rate", true)),
            Err(Error::Retry(_))
        ));
        assert_eq!(
            answer(403, " no ").success(|_| None).map(drop),
            Err(Error::Reject("api.example.org answered 403: no".into()))
        );
    }

    #[test]
    fn a_request_not_sent_is_refused_where_its_host_is_not_granted() {
        assert!(matches!(
            unsent("api.example.org", &ErrorCode::HttpRequestDenied),
            Error::Reject(_)
        ));
        assert!(matches!(
            unsent("api.example.org", &ErrorCode::ConnectionRefused),
            Error::Retry(_)
        ));
    }

    #[test]
    fn a_body_reads_as_json() {
        assert_eq!(answer(200, "[1]").json::<Vec<u8>>(), Ok(vec![1]));
        assert!(answer(200, "[").json::<Vec<u8>>().is_err());
    }
}
