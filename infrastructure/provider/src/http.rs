//! A vendor's REST API, called through `wasi:http/client` with a bearer token and JSON.
//!
//! [`Client`] sends a vendor's requests, with its token and headers and locket's `User-Agent`,
//! and returns each response with its whole body, or reads it with the vendor's reason: it
//! decodes a response, finds an object that may be absent, and removes one. A request that the
//! host refused without acting on it ([`Error::Refused`]) is sent again, after the host's
//! `Retry-After` or else after a wait of one second, doubled up to sixteen, up to eight times,
//! while the waits total at most a minute; no other request is sent again, since the host may
//! have acted on it.
//! [`Answer::success`] returns a response whose status is a success, and [`Error::Refused`] or
//! [`Error::Status`] with the host's reason otherwise. Each failure is an [`Error`], whose cause
//! is its source; it is transient ([`Transient`](locket::schema::Transient)) if the host may
//! later answer the same request: no response, a refusal, or a server error (5xx).

use std::fmt;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _, Sleeper};
use bytes::Bytes;
use controller::Permit;
use futures::{Stream, TryStreamExt as _};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyDataStream, BodyExt as _, Full};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{Response, http_from_wasi_response, http_into_wasi_request};

use crate::Error;

/// The `User-Agent` of every request, which some hosts require.
const USER_AGENT: &str = concat!("locket/", env!("CARGO_PKG_VERSION"));

/// The waits before a refused request is sent again where the host does not say how long to
/// wait: one second, doubled up to sixteen, up to eight times.
const RESENDS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(16))
    .with_max_times(8);

/// The most that the waits before a refused request is sent again total. A refusal whose wait
/// would take them beyond it is returned.
const RESENT: Duration = Duration::from_secs(60);

/// Returns a `method` request to `uri` with `body` as JSON, and the bearer token `token` if one
/// is given.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `uri` is not a valid URI or `token` is not a valid header
/// value.
fn request(
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Bytes,
) -> Result<Request<Bytes>, Error> {
    let mut request = Request::builder().method(method).uri(uri);
    if !body.is_empty() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    request.body(body).map_err(|source| Error::Invalid {
        uri: uri.to_owned(),
        source: source.into(),
    })
}

/// Returns the URL of `path` below `base`, with `query`. Each segment of `path` is one segment of the
/// URL, with any `/`, `?` or `%` in it percent-encoded.
///
/// # Panics
///
/// Panics if `base` is not the URL of a host.
pub fn url<S: AsRef<str>>(base: &str, path: &[S], query: &[(&str, &str)]) -> Url {
    let mut url = Url::parse(base).expect("a vendor's API is a URL");
    (url.path_segments_mut())
        .expect("a vendor's API is the URL of a host")
        .pop_if_empty()
        .extend(path);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url
}

/// A write to a vendor's API, as a step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    /// The method.
    pub method: Method,
    /// The path, below that of the place that the step is planned for.
    pub path: Vec<String>,
    /// The body.
    pub body: Option<Value>,
}

impl Write {
    /// Returns the write of `body` to `path` with `method`.
    pub fn new(method: Method, path: &[&str], body: Option<Value>) -> Write {
        Write {
            method,
            path: path.iter().map(|&segment| segment.to_owned()).collect(),
            body,
        }
    }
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

/// The content of a host's error response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    /// The host's message.
    pub message: String,
    /// What the response means for the request.
    pub means: Means,
}

/// What an error response means for its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Means {
    /// The host does not do it.
    Failed,
    /// The host has not acted on it and says to send it again later, as for its rate limit.
    Refused,
    /// The host has done it before, as where a record to create exists as asked.
    Done,
}

/// Sends `request` with [`USER_AGENT`], and returns the response with its whole body and the
/// request's host. While the host refuses the request, as `reason` reads its response
/// ([`Answer::success`]), the request is sent again after a wait: the host's `Retry-After`, or
/// else the next of [`RESENDS`]. No other request is sent again.
///
/// # Errors
///
/// Returns [`Error::Refused`] once the waits would total more than [`RESENT`] or [`RESENDS`]
/// ends, [`Error::Invalid`] if `wasi:http` cannot carry the request, and [`Error::Unanswered`] if
/// the host does not respond.
async fn send(
    request: Request<Bytes>,
    reason: impl Fn(&Answer) -> Option<Reason>,
) -> Result<Answer, Error> {
    resent(request, reason, sent, locket::sleep).await
}

/// Sends `request` through `send`, and again after each wait that `sleep` sleeps while the host
/// refuses it ([`send`]).
async fn resent<F>(
    request: Request<Bytes>,
    reason: impl Fn(&Answer) -> Option<Reason>,
    send: impl Fn(Request<Bytes>) -> F,
    sleep: impl Sleeper,
) -> Result<Answer, Error>
where
    F: Future<Output = Result<Answer, Error>>,
{
    let attempt = || async {
        let answer = send(request.clone()).await?;
        match answer.failure(&reason) {
            Some(refused @ Error::Refused { .. }) => Err(refused),
            _ => Ok(answer),
        }
    };
    let mut waited = Duration::ZERO;
    let wait = move |refused: &Error, next: Option<Duration>| {
        let after = match refused {
            Error::Refused { after, .. } => *after,
            _ => None,
        };
        let wait = after.unwrap_or(next?);
        waited += wait;
        (waited <= RESENT).then_some(wait)
    };
    attempt
        .retry(RESENDS)
        .sleep(sleep)
        .when(|error| matches!(error, Error::Refused { .. }))
        .adjust(wait)
        .await
}

/// Sends `request` once with [`USER_AGENT`] ([`send`]).
async fn sent(request: Request<Bytes>) -> Result<Answer, Error> {
    let (host, response) = opened(request).await?;
    let (parts, body) = response.into_parts();
    let body = body.collect().await;
    Ok(Answer {
        status: parts.status,
        headers: parts.headers,
        body: body.map_err(|source| unsent(&host, source))?.to_bytes(),
        host,
    })
}

/// Sends `request` once with [`USER_AGENT`], and returns its host and the response, whose body is not
/// read yet.
async fn opened(mut request: Request<Bytes>) -> Result<(String, Response), Error> {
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
    Ok((host, response))
}

/// The most redirects that [`fetch`] follows.
const REDIRECTS: usize = 5;

/// Returns the bytes of the file at `url` as they arrive, after following redirects.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `url`, or a redirect's, is not a valid URI, [`Error::Unanswered`] if the
/// host does not respond, and [`Error::Refused`] or [`Error::Status`] if it does not return the file. An
/// item is the failure of the connection, [`Error::Unanswered`].
///
/// # Panics
///
/// Never panics: a status that is not a success is a failure.
pub async fn fetch(
    url: &str,
) -> Result<impl Stream<Item = Result<Bytes, Error>> + Unpin + use<>, Error> {
    let invalid = |uri: &str, source: url::ParseError| Error::Invalid {
        uri: uri.to_owned(),
        source: source.into(),
    };
    let mut url = Url::parse(url).map_err(|source| invalid(url, source))?;
    let mut redirects = 0;
    loop {
        let request = request(Method::GET, url.as_str(), None, Bytes::new())?;
        let (host, response) = opened(request).await?;
        let (parts, body) = response.into_parts();
        if parts.status.is_success() {
            let body = BodyDataStream::new(body);
            return Ok(body.map_err(move |source| unsent(&host, source)));
        }
        let location = parts.headers.get(header::LOCATION);
        let location = location.and_then(|location| location.to_str().ok());
        match location {
            Some(location) if parts.status.is_redirection() && redirects < REDIRECTS => {
                url = url
                    .join(location)
                    .map_err(|source| invalid(location, source))?;
                redirects += 1;
            }
            _ => {
                let answer = Answer {
                    host,
                    status: parts.status,
                    headers: parts.headers,
                    body: Bytes::new(),
                };
                let failure = answer.failure(|_| None);
                return Err(failure.expect("a status that is not a success is a failure"));
            }
        }
    }
}

/// Returns the error for a request to `host` that `wasi:http` did not send, or whose response
/// did not arrive complete.
fn unsent(host: &str, source: ErrorCode) -> Error {
    let host = host.to_owned();
    Error::Unanswered { host, source }
}

impl Answer {
    /// Returns the response if its status is a success.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Refused`] if the host refused the request: its status is 429 or 503, or
    /// the reason that `reason` reads from the response is a refusal. Returns [`Error::Status`]
    /// otherwise. The error has the reason that `reason` reads, or the start of the body if it
    /// reads none.
    pub fn success(self, reason: impl FnOnce(&Answer) -> Option<Reason>) -> Result<Answer, Error> {
        match self.failure(reason) {
            Some(failure) => Err(failure),
            None => Ok(self),
        }
    }

    /// Returns the error that the response is ([`Answer::success`]), or `None` if its status is
    /// a success.
    fn failure(&self, reason: impl FnOnce(&Answer) -> Option<Reason>) -> Option<Error> {
        if self.status.is_success() {
            return None;
        }
        let reason = reason(self).unwrap_or_else(|| Reason {
            message: String::from_utf8_lossy(&self.body)
                .trim()
                .chars()
                .take(200)
                .collect(),
            means: Means::Failed,
        });
        let (host, status) = (self.host.clone(), self.status);
        let limited = [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ];
        Some(
            if reason.means == Means::Refused || limited.contains(&status) {
                Error::Refused {
                    host,
                    status,
                    reason,
                    after: after(&self.headers),
                }
            } else {
                Error::Status {
                    host,
                    status,
                    reason,
                }
            },
        )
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

/// A client of a vendor's JSON API. It sends each request with the bearer token and the headers
/// it was created with, and reads each error response with the vendor's `reason`
/// ([`Answer::success`]). It is the one way a provider sends a request.
#[derive(Clone)]
pub struct Client {
    token: Option<String>,
    headers: HeaderMap,
    reason: fn(&Answer) -> Option<Reason>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client that sends the bearer token `token` and reads an error response with
    /// `reason`.
    #[must_use]
    pub fn new(token: String, reason: fn(&Answer) -> Option<Reason>) -> Client {
        Client {
            token: Some(token),
            headers: HeaderMap::new(),
            reason,
        }
    }

    /// Creates a client that sends no token, for a request that carries its credential itself,
    /// and reads an error response with `reason`.
    #[must_use]
    pub fn unauthenticated(reason: fn(&Answer) -> Option<Reason>) -> Client {
        Client {
            token: None,
            headers: HeaderMap::new(),
            reason,
        }
    }

    /// Returns the client, which also sends the header `name` with `value` in each request. A
    /// `Content-Type` replaces that of a JSON body.
    #[must_use]
    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Client {
        self.headers.insert(name, value);
        self
    }

    /// Sends `method` to `url` with `body` as JSON, sending it again while the host refuses it
    /// as the module describes, and returns the response whatever its status.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the request is not a valid HTTP request, [`Error::Unanswered`]
    /// if the host does not respond, and [`Error::Refused`] if it refuses the request after it was
    /// sent again for a minute.
    pub async fn send(&self, method: Method, url: &str, body: Bytes) -> Result<Answer, Error> {
        let mut request = request(method, url, self.token.as_deref(), body)?;
        request.headers_mut().extend(self.headers.clone());
        send(request, self.reason).await
    }

    /// Sends `method` to `url` with `body` as JSON, and returns the response decoded as `T`. An
    /// empty body decodes as JSON's `null`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Client::send`] and of [`Answer::success`], and [`Error::Decode`]
    /// if the body is not JSON of type `T`.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        body: Bytes,
    ) -> Result<T, Error> {
        let answer = self.send(method, url, body).await?.success(self.reason)?;
        if answer.body.is_empty() {
            return serde_json::from_value(Value::Null).map_err(|source| Error::Decode {
                host: answer.host,
                source,
            });
        }
        answer.json()
    }

    /// Reads `url`: returns the response, whose status is a success.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Client::send`] and of [`Answer::success`].
    pub async fn read(&self, url: &str) -> Result<Answer, Error> {
        let answer = self.send(Method::GET, url, Bytes::new()).await?;
        answer.success(self.reason)
    }

    /// Writes `body` to `url` with `method`, as the loop of a controller permits. Returns the
    /// response, whose status is a success unless there was nothing left to do: the object to
    /// delete does not exist (404), or the vendor says that the request was done before
    /// ([`Means::Done`]).
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Client::send`] and of [`Answer::success`].
    pub async fn write(
        &self,
        _: &Permit,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Answer, Error> {
        let deletes = method == Method::DELETE;
        let answer = self
            .send(method, url, body.map_or_else(Bytes::new, json))
            .await?;
        let absent = deletes && answer.status == StatusCode::NOT_FOUND;
        let done = || (self.reason)(&answer).is_some_and(|reason| reason.means == Means::Done);
        if absent || (!answer.status.is_success() && done()) {
            return Ok(answer);
        }
        answer.success(self.reason)
    }

    /// Returns the object at `url` decoded as `T`, or `None` if it does not exist (404).
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Client::call`].
    pub async fn find<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>, Error> {
        let answer = self.send(Method::GET, url, Bytes::new()).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(answer.success(self.reason)?.json()?))
    }

    /// Deletes the object at `url`. Succeeds if it does not exist (404).
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Client::send`] and of [`Answer::success`].
    pub async fn remove(&self, url: &str) -> Result<(), Error> {
        let answer = self.send(Method::DELETE, url, Bytes::new()).await?;
        if answer.status != StatusCode::NOT_FOUND {
            answer.success(self.reason)?;
        }
        Ok(())
    }
}

/// Returns the wait that `headers` ask for before a request is sent again: their `Retry-After`,
/// if it is a number of seconds.
fn after(headers: &HeaderMap) -> Option<Duration> {
    let after = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    after.trim().parse().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use locket::schema::Transient as _;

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

    /// Returns the response with `status` that asks for a wait of `seconds` before the request
    /// is sent again.
    fn limited(status: StatusCode, seconds: u64) -> Answer {
        let mut answer = answered(status);
        (answer.headers).insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        answer
    }

    /// Returns the error of a response with `status` and the reason `reason`.
    fn refused(status: StatusCode, reason: Option<Reason>) -> Error {
        let refused = answered(status).success(|_| reason);
        refused.expect_err("a status that is not a success")
    }

    /// Sends a `method` request through [`resent`] to a host that answers with each of `answers`
    /// in turn, and returns the result, the number of times the request was sent, and each wait
    /// before it was sent again.
    async fn resend(
        method: Method,
        answers: Vec<Result<Answer, Error>>,
    ) -> (Result<Answer, Error>, usize, Vec<Duration>) {
        let uri = "https://api.example.org/things";
        let request = request(method, uri, Some("t"), Bytes::new());
        let request = request.expect("a valid request");
        let (answers, sends) = (RefCell::new(answers.into_iter()), Cell::new(0));
        let send = |_| {
            sends.set(sends.get() + 1);
            let answer = answers.borrow_mut().next();
            std::future::ready(answer.expect("an answer to each request"))
        };
        let waits = Rc::new(RefCell::new(Vec::new()));
        let waited = Rc::clone(&waits);
        let sleep = move |wait| {
            waited.borrow_mut().push(wait);
            std::future::ready(())
        };
        let resent = resent(request, |_| None, send, sleep).await;
        (resent, sends.get(), waits.take())
    }

    #[test]
    fn a_rate_limit_or_a_server_error_is_transient() {
        let statuses = [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY];
        let transient = statuses.map(|status| refused(status, None).is_transient());
        assert_eq!(transient, [true, true]);
    }

    #[test]
    fn a_rate_limit_or_unavailability_is_a_refusal() {
        let statuses = [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ];
        for status in statuses {
            assert_matches!(refused(status, None), Error::Refused { .. });
        }
        assert_matches!(refused(StatusCode::BAD_GATEWAY, None), Error::Status { .. });
    }

    #[test]
    fn a_client_error_is_not_transient() {
        let refused = refused(StatusCode::FORBIDDEN, None);
        assert_matches!(&refused, Error::Status { status, .. } if *status == StatusCode::FORBIDDEN);
        assert!(!refused.is_transient());
    }

    #[test]
    fn a_client_error_the_host_marks_as_a_refusal_is_a_transient_refusal() {
        let reason = Reason {
            message: "slow down".to_owned(),
            means: Means::Refused,
        };
        let refused = refused(StatusCode::FORBIDDEN, Some(reason));
        assert_matches!(&refused, Error::Refused { .. });
        assert!(refused.is_transient());
    }

    #[test]
    fn an_error_without_a_reason_reads_as_the_start_of_its_body() {
        let refused = refused(StatusCode::BAD_REQUEST, None);
        assert_matches!(refused, Error::Status { reason, .. } if reason.message == "{}");
    }

    #[test]
    fn a_name_is_one_segment_of_the_path() {
        let path = ["repos", "example", "../site?x"];
        let url = url("https://api.example.org/v4/", &path, &[("role", "admin")]);
        let expected = "https://api.example.org/v4/repos/example/..%2Fsite%3Fx?role=admin";
        assert_eq!(url.as_str(), expected);
    }

    #[test]
    fn a_body_of_another_type_does_not_decode() {
        let decoded = answered(StatusCode::OK).json::<Vec<u8>>();
        assert_matches!(decoded, Err(Error::Decode { .. }));
    }

    #[tokio::test]
    async fn a_refused_request_is_sent_again_after_the_wait_the_host_asks_for() {
        let answers = vec![
            Ok(limited(StatusCode::TOO_MANY_REQUESTS, 7)),
            Ok(answered(StatusCode::SERVICE_UNAVAILABLE)),
            Ok(answered(StatusCode::CREATED)),
        ];
        let (resent, sends, waits) = resend(Method::POST, answers).await;
        assert_matches!(resent, Ok(answer) if answer.status == StatusCode::CREATED);
        assert_eq!(sends, 3);
        assert_eq!(waits, [Duration::from_secs(7), Duration::from_secs(2)]);
    }

    #[tokio::test]
    async fn a_post_the_host_may_have_acted_on_is_not_sent_again() {
        let unanswered = Error::Unanswered {
            host: "api.example.org".to_owned(),
            source: ErrorCode::ConnectionTerminated,
        };
        let failed = resend(
            Method::POST,
            vec![Err(unanswered), Ok(answered(StatusCode::OK))],
        );
        let (failed, sends, waits) = failed.await;
        assert_matches!(failed, Err(Error::Unanswered { .. }));
        assert_eq!((sends, waits), (1, Vec::new()));
        let answers = vec![
            Ok(answered(StatusCode::BAD_GATEWAY)),
            Ok(answered(StatusCode::OK)),
        ];
        let (answered, sends, waits) = resend(Method::POST, answers).await;
        assert_matches!(answered, Ok(answer) if answer.status == StatusCode::BAD_GATEWAY);
        assert_eq!((sends, waits), (1, Vec::new()));
    }

    #[tokio::test]
    async fn a_refusal_that_outlasts_the_bound_is_returned() {
        let answers = vec![
            Ok(limited(StatusCode::TOO_MANY_REQUESTS, 61)),
            Ok(answered(StatusCode::OK)),
        ];
        let (resent, sends, waits) = resend(Method::GET, answers).await;
        assert_eq!((sends, waits), (1, Vec::new()));
        let refused = resent.expect_err("a refusal");
        let after = Some(Duration::from_secs(61));
        assert_matches!(&refused, Error::Refused { after: waited, .. } if *waited == after);
        assert!(refused.is_transient());
        let refusals = (0..9).map(|_| Ok(answered(StatusCode::SERVICE_UNAVAILABLE)));
        let (resent, sends, waits) = resend(Method::GET, refusals.collect()).await;
        assert_matches!(resent, Err(Error::Refused { .. }));
        assert_eq!(sends, 7);
        assert_eq!(waits.iter().sum::<Duration>(), Duration::from_secs(47));
    }
}
