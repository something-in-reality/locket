//! Requests of a vendor's API through `wasi:http`, the host the component is granted.

use bytes::Bytes;
use http::{HeaderMap, Request, StatusCode};
use http_body_util::{BodyExt as _, Full};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use crate::Failure;

/// The `User-Agent` of every request, which some vendors require.
pub const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// Returns the request of `method` to `uri` with `body`, carrying the bearer token `token`.
///
/// # Errors
///
/// [`Failure::Refused`] where `uri` is no URI or `token` no header's value.
pub fn request(method: http::Method, uri: &str, token: &str, body: Bytes) -> Result<Request<Bytes>, Failure> {
    let mut request = Request::builder().method(method).uri(uri);
    if !body.is_empty() {
        request = request.header(http::header::CONTENT_TYPE, "application/json");
    }
    request
        .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body)
        .map_err(|_| Failure::Refused(format!("invalid request of `{uri}`")))
}

/// An answer of a vendor's API: its status, headers and body, and the host that sent it.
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

/// Sends `request` and returns the answer, its body read whole.
///
/// # Errors
///
/// [`Failure::Unanswered`] where the host does not answer, and [`Failure::Refused`] where
/// `request` cannot be sent as it is.
pub async fn send(mut request: Request<Bytes>) -> Result<Answer, Failure> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    request.headers_mut().insert(http::header::USER_AGENT, USER_AGENT.parse().expect("a header value"));
    let unanswered = |code| Failure::Unanswered(format!("{host} did not answer: {code:?}"));
    let request = http_into_wasi_request(request.map(Full::new))
        .map_err(|code| Failure::Refused(format!("invalid request of {host}: {code:?}")))?;
    let response = wasip3::http::client::send(request).await.map_err(unanswered)?;
    let response = http_from_wasi_response(response).map_err(unanswered)?;
    let (parts, body) = response.into_parts();
    let body = body.collect().await.map_err(unanswered)?.to_bytes();
    Ok(Answer { host: host.clone(), status: parts.status, headers: parts.headers, body })
}

/// Returns `value` as a JSON body.
pub fn json<T: Serialize + ?Sized>(value: &T) -> Bytes {
    serde_json::to_vec(value).expect("a vendor's request serializes to JSON").into()
}

impl Answer {
    /// Returns the answer where its status is a success.
    ///
    /// # Errors
    ///
    /// The failure the status stands for, with the message `message` reads from the body, or
    /// the body's start where it reads none: [`Failure::Unanswered`] for a server's error or a
    /// rate limit, and [`Failure::Refused`] for any other status.
    pub fn success(self, message: impl FnOnce(&[u8]) -> Option<String>) -> Result<Answer, Failure> {
        if self.status.is_success() {
            return Ok(self);
        }
        let text = message(&self.body).unwrap_or_else(|| {
            String::from_utf8_lossy(&self.body).trim().chars().take(200).collect()
        });
        let text = format!("{} answered {}: {text}", self.host, self.status.as_u16());
        Err(match self.status {
            StatusCode::TOO_MANY_REQUESTS => Failure::Unanswered(text),
            status if status.is_server_error() => Failure::Unanswered(text),
            _ => Failure::Refused(text),
        })
    }

    /// Returns the body as the JSON of `T`.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] where the body is not.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Failure> {
        serde_json::from_slice(&self.body)
            .map_err(|error| Failure::Refused(format!("undecodable answer of {}: {error}", self.host)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, body: &'static str) -> Answer {
        Answer {
            host: "api.example.com".into(),
            status: StatusCode::from_u16(status).expect("a status"),
            headers: HeaderMap::new(),
            body: Bytes::from_static(body.as_bytes()),
        }
    }

    // A success is the answer; a server's error or a rate limit is unanswered, and any other
    // status refused, with the message read from the body or else the body.
    #[test]
    fn a_status_is_a_failure_of_its_kind() {
        assert!(answer(200, "{}").success(|_| None).is_ok());
        assert_eq!(
            answer(503, "busy").success(|_| None).map(drop),
            Err(Failure::Unanswered("api.example.com answered 503: busy".into()))
        );
        assert_eq!(
            answer(429, "").success(|_| Some("slow down".into())).map(drop),
            Err(Failure::Unanswered("api.example.com answered 429: slow down".into()))
        );
        assert_eq!(
            answer(403, " no ").success(|_| None).map(drop),
            Err(Failure::Refused("api.example.com answered 403: no".into()))
        );
    }

    #[test]
    fn a_body_reads_as_json() {
        assert_eq!(answer(200, "[1]").json::<Vec<u8>>(), Ok(vec![1]));
        assert!(answer(200, "[").json::<Vec<u8>>().is_err());
    }
}
