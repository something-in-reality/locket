//! A REST API, called with a bearer token and JSON.
//!
//! A request that the host refused without acting on it is sent again after a wait. No other is: the host
//! may have acted on it.

use std::fmt;
use std::future::ready;
use std::rc::Rc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _, Sleeper};
use bytes::Bytes;
use controller::Permit;
use futures::{Stream, TryStreamExt as _};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyDataStream, BodyExt as _, Full};
use locket::schema::identity::VERSION;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::Semaphore;
use url::Url;
use wasip3::http::types::ErrorCode;
use wasip3::http_compat::{Response, http_from_wasi_response, http_into_wasi_request};

use crate::Error;

/// The waits before a refused request is sent again, where the host asks for none.
const RESENDS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(16))
    .with_max_times(8);

/// The most that the waits of a request total.
const RESENT: Duration = Duration::from_secs(60);

/// The most requests that a component has open at once, so a provider may ask for all that it needs.
/// GitHub refuses more than 100, and advises to make few
/// (<https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api>).
const AT_ONCE: usize = 4;

static OPEN: Semaphore = Semaphore::const_new(AT_ONCE);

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

/// Returns the URL of `path` below `base`, with `query`, where any `/`, `?` or `%` in a segment is
/// percent-encoded.
pub fn url<S: AsRef<str>>(base: &str, path: &[S], query: &[(&str, &str)]) -> Url {
    let mut url = Url::parse(base).expect("a provider's API is a URL");
    (url.path_segments_mut())
        .expect("a provider's API is the URL of a host")
        .pop_if_empty()
        .extend(path);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url
}

/// A write to a provider's API, as a step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub method: Method,
    /// Below the path of the place that the step is planned for.
    pub path: Vec<String>,
    pub body: Option<Value>,
}

impl Write {
    /// Creates the write of `body` to `path` with `method`.
    pub fn new(method: Method, path: &[&str], body: Option<Value>) -> Write {
        Write {
            method,
            path: path.iter().map(|&segment| segment.to_owned()).collect(),
            body,
        }
    }
}

/// Returns `value` as a JSON body.
pub fn json<T: Serialize + ?Sized>(value: &T) -> Bytes {
    serde_json::to_vec(value)
        .expect("a request's body serializes to JSON")
        .into()
}

/// A host's response, with its whole body.
#[derive(Debug, Clone)]
pub struct Answer {
    pub host: String,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// What a provider says in an error response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub message: String,
    pub means: Means,
}

/// What an error response means for its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Means {
    Failed,
    /// The host has not acted on it, and says to send it again later.
    Refused,
    /// The host has done it before, as where the record to create exists.
    Done,
}

/// Sends `request` by `send`, and again after a wait each time that the host refuses it.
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

async fn sent(request: Request<Bytes>) -> Result<Answer, Error> {
    let _open = OPEN.acquire().await.expect("nothing closes it");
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

/// Sends `request` once, and returns its host and the response, whose body is not read yet.
async fn opened(mut request: Request<Bytes>) -> Result<(String, Response), Error> {
    let host = request.uri().host().unwrap_or_default().to_owned();
    // Some hosts refuse a request without one.
    let agent = HeaderValue::from_str(&format!("locket/{VERSION}")).expect("a version is ASCII");
    request.headers_mut().insert(header::USER_AGENT, agent);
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

const REDIRECTS: usize = 5;

/// Returns the bytes of the file at `url` as they arrive, after following redirects.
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

fn unsent(host: &str, source: ErrorCode) -> Error {
    let host = host.to_owned();
    Error::Unanswered { host, source }
}

impl Answer {
    /// Returns the response if its status is a success, and otherwise its error, with what `reason` reads
    /// or else the start of the body.
    pub fn success(self, reason: impl FnOnce(&Answer) -> Option<Reason>) -> Result<Answer, Error> {
        match self.failure(reason) {
            Some(failure) => Err(failure),
            None => Ok(self),
        }
    }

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

    /// Returns where the response redirects the request that `url` had, if that is at the same host.
    fn moved(&self, url: &str) -> Option<Url> {
        let location = self.headers.get(header::LOCATION)?.to_str().ok()?;
        let from = Url::parse(url).ok()?;
        let to = from.join(location).ok()?;
        (self.status.is_redirection() && to.origin() == from.origin()).then_some(to)
    }

    /// Parses the body.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.body).map_err(|source| Error::Decode {
            host: self.host.clone(),
            source,
        })
    }
}

/// A client of a provider's JSON API, which reads its error responses with the provider's `reason`.
#[derive(Clone)]
pub struct Client {
    token: Option<String>,
    headers: HeaderMap,
    reason: fn(&Answer) -> Option<Reason>,
    /// What answers in place of the internet, if anything does.
    stand_in: Option<StandIn>,
}

type StandIn = Rc<dyn Fn(Request<Bytes>) -> http::Response<Bytes>>;

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client that sends the bearer token `token`.
    #[must_use]
    pub fn new(token: String, reason: fn(&Answer) -> Option<Reason>) -> Client {
        Client {
            token: Some(token),
            headers: HeaderMap::new(),
            reason,
            stand_in: None,
        }
    }

    /// Creates a client that sends no token, for requests that carry their credential themselves.
    #[must_use]
    pub fn unauthenticated(reason: fn(&Answer) -> Option<Reason>) -> Client {
        Client {
            token: None,
            headers: HeaderMap::new(),
            reason,
            stand_in: None,
        }
    }

    /// Returns the client with each of its requests answered by `answer`, and sent again at once where that
    /// refuses one: what a unit test has in place of a provider's API.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures::FutureExt as _;
    /// use http::{Request, Response};
    /// use provider::http::Client;
    /// use serde_json::{Value, json};
    ///
    /// let answer = |request: Request<_>| Response::new(format!("{:?}", request.uri().path()).into());
    /// let client = Client::new("token".to_owned(), |_| None).to(answer);
    /// let found = client.find::<Value>("https://api.example.org/desk");
    /// let found = found.now_or_never().expect("the answer is there at once");
    /// assert_eq!(found.expect("a success"), Some(json!("/desk")));
    /// ```
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn to(self, answer: impl Fn(Request<Bytes>) -> http::Response<Bytes> + 'static) -> Client {
        Client {
            stand_in: Some(Rc::new(answer)),
            ..self
        }
    }

    /// Returns the client, which also sends the header `name`. A `Content-Type` replaces that of a JSON
    /// body.
    #[must_use]
    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Client {
        self.headers.insert(name, value);
        self
    }

    /// Sends `method` to `url` with `body` as JSON, and returns the response whatever its status.
    pub async fn send(&self, method: Method, url: &str, body: Bytes) -> Result<Answer, Error> {
        let mut request = request(method, url, self.token.as_deref(), body)?;
        request.headers_mut().extend(self.headers.clone());
        let Some(stand_in) = &self.stand_in else {
            return resent(request, self.reason, sent, locket::sleep).await;
        };
        let answered = |request: Request<Bytes>| {
            let host = request.uri().host().unwrap_or_default().to_owned();
            let (parts, body) = stand_in(request).into_parts();
            ready(Ok(Answer {
                host,
                status: parts.status,
                headers: parts.headers,
                body,
            }))
        };
        resent(request, self.reason, answered, |_| ready(())).await
    }

    /// Sends `method` to `url` with `body` as JSON, and returns the response decoded as `T`, an empty one
    /// as `null`.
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

    /// Reads `url`, whose status is a success.
    pub async fn read(&self, url: &str) -> Result<Answer, Error> {
        let answer = self.send(Method::GET, url, Bytes::new()).await?;
        answer.success(self.reason)
    }

    /// Writes `body` to `url` with `method`. It succeeds where nothing is left to do: what it deletes does
    /// not exist, or the provider says that it was done before ([`Means::Done`]).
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

    /// Returns the object at `url`, or `None` if it does not exist (404). A redirect is followed once, to the
    /// same host alone, as the request has the token.
    pub async fn find<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>, Error> {
        let mut answer = self.send(Method::GET, url, Bytes::new()).await?;
        if let Some(moved) = answer.moved(url) {
            answer = self.send(Method::GET, moved.as_str(), Bytes::new()).await?;
        }
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(answer.success(self.reason)?.json()?))
    }

    /// Deletes the object at `url`, if it exists.
    pub async fn remove(&self, url: &str) -> Result<(), Error> {
        let answer = self.send(Method::DELETE, url, Bytes::new()).await?;
        if answer.status != StatusCode::NOT_FOUND {
            answer.success(self.reason)?;
        }
        Ok(())
    }
}

/// Returns the `Retry-After` of `headers`, if it is a number of seconds.
fn after(headers: &HeaderMap) -> Option<Duration> {
    let after = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    after.trim().parse().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// Returns a response with `status`, which asks for a wait of `after` seconds, if any.
    fn answer(status: StatusCode, after: Option<u64>) -> Result<Answer, Error> {
        let after = after.map(|after| (header::RETRY_AFTER, HeaderValue::from(after)));
        Ok(Answer {
            host: "api.example.org".to_owned(),
            status,
            headers: after.into_iter().collect(),
            body: Bytes::new(),
        })
    }

    /// Posts to a host that answers with each of `answers` in turn. Returns the last status, if there is one, the
    /// number of times that the request is sent, and the seconds of each wait between.
    async fn posted(answers: Vec<Result<Answer, Error>>) -> (Option<StatusCode>, usize, Vec<u64>) {
        let request = request(Method::POST, "https://api.example.org/", None, Bytes::new());
        let (answers, sends) = (RefCell::new(answers.into_iter()), Cell::new(0));
        let send = |_| {
            sends.set(sends.get() + 1);
            ready(
                answers
                    .borrow_mut()
                    .next()
                    .expect("an answer to each request"),
            )
        };
        let waits = Rc::new(RefCell::new(Vec::new()));
        let waited = Rc::clone(&waits);
        let sleep = move |wait: Duration| {
            waited.borrow_mut().push(wait.as_secs());
            ready(())
        };
        let last = match resent(request.expect("a request"), |_| None, send, sleep).await {
            Ok(Answer { status, .. }) | Err(Error::Refused { status, .. }) => Some(status),
            Err(_) => None,
        };
        (last, sends.get(), waits.take())
    }

    #[test]
    fn a_redirect_is_followed_to_the_same_host_alone() {
        let moved = |status, location: &'static str| {
            let mut answer = answer(status, None).expect("an answer");
            let location = HeaderValue::from_static(location);
            answer.headers.insert(header::LOCATION, location);
            let moved = answer.moved("https://api.example.org/repos/old");
            moved.map(|url| url.to_string())
        };
        let there = "https://api.example.org/repositories/7";
        for location in [there, "/repositories/7"] {
            let to = moved(StatusCode::MOVED_PERMANENTLY, location);
            assert_eq!(to.as_deref(), Some(there));
        }
        assert_eq!(moved(StatusCode::CREATED, there), None);
        for other in ["https://example.org/7", "http://api.example.org/7"] {
            assert_eq!(moved(StatusCode::MOVED_PERMANENTLY, other), None);
        }
    }

    const REFUSED: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

    #[tokio::test]
    async fn a_refused_request_is_sent_again_after_the_wait_that_the_host_asks_for() {
        let limited = answer(StatusCode::TOO_MANY_REQUESTS, Some(7));
        let created = StatusCode::CREATED;
        let answers = vec![limited, answer(REFUSED, None), answer(created, None)];
        assert_eq!(posted(answers).await, (Some(created), 3, vec![7, 2]));
    }

    #[tokio::test]
    async fn a_request_that_the_host_may_have_acted_on_is_not_sent_again() {
        let unanswered = Error::Unanswered {
            host: "api.example.org".to_owned(),
            source: ErrorCode::ConnectionTerminated,
        };
        assert_eq!(posted(vec![Err(unanswered)]).await, (None, 1, vec![]));
        let failed = StatusCode::BAD_GATEWAY;
        let answers = vec![answer(failed, None)];
        assert_eq!(posted(answers).await, (Some(failed), 1, vec![]));
    }

    #[tokio::test]
    async fn a_refused_request_is_sent_again_for_at_most_a_minute() {
        let answers = vec![answer(REFUSED, Some(61))];
        assert_eq!(posted(answers).await, (Some(REFUSED), 1, vec![]));
        let answers = (0..7).map(|_| answer(REFUSED, None)).collect();
        let waits = vec![1, 2, 4, 8, 16, 16];
        assert_eq!(posted(answers).await, (Some(REFUSED), 7, waits));
    }

    #[test]
    fn a_name_is_one_segment_of_the_path() {
        let url = url(
            "https://api.example.org/v4/",
            &["repos", "../site?x"],
            &[("role", "admin")],
        );
        assert_eq!(
            url.as_str(),
            "https://api.example.org/v4/repos/..%2Fsite%3Fx?role=admin"
        );
    }
}
