//! The HTTP client every provider module calls its API with, its bounds and agent, which
//! octocrab's client takes too; the one loop a request is sent again by ([`retry`]): after a rate
//! limit, for as long as the provider asks within [`LIMITED`], and after a lost or failed answer
//! as [`again`] says; the pace of one token's writes ([`Pace`]); the wait on an object just made,
//! or on what is written under it, while its provider answers it absent or not yet shown
//! ([`found`]); and how an answer becomes a [`Failure`]
//! ([`call`], [`Api`], [`Failed::answered`]) and its body a value with the paths it holds that
//! the value's type neither reads nor ignores ([`Answer`], [`read`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Once};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, Request, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_ignored::Path;
use serde_json::Value as Json;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// How long one request has to be answered.
pub(crate) const REQUEST: Duration = Duration::from_secs(60);

/// How long one request has to connect.
pub(crate) const CONNECT: Duration = Duration::from_secs(15);

/// Returns the `User-Agent` every request names, which GitHub and Resend require.
pub(crate) fn agent() -> String {
    format!("locket/{}", identity::VERSION)
}

/// Returns the client every provider's calls go through: rustls on ring with the Mozilla roots,
/// each request bounded and naming locket as its agent.
pub(crate) fn client() -> reqwest::Client {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports rustls' default protocol versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(agent())
        .connect_timeout(CONNECT)
        .timeout(REQUEST)
        .build()
        .expect("a client of a preconfigured rustls backend builds")
}

/// How a request whose answer was lost or failed is sent again: twice, after half a second
/// doubled per attempt up to eight seconds, with jitter.
const RETRY: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(500))
    .with_max_delay(Duration::from_secs(8))
    .with_max_times(2)
    .with_jitter();

/// How a rate-limited request waits where its provider states no wait: a second, doubled per
/// attempt up to a minute, with jitter.
const WAITING: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(60))
    .without_max_times()
    .with_jitter();

/// How long one request waits out its provider's rate limits in all.
pub(crate) const LIMITED: Duration = Duration::from_secs(180);

/// How a request is sent again while its provider has not yet settled what it names: after a
/// second, doubled per attempt up to eight seconds, for a minute in all. [`found`] reads an
/// object just made by it; a provider's own wait for an operation it is finishing takes it too.
pub(crate) const SETTLING: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(8))
    .without_max_times()
    .with_total_delay(Some(Duration::from_secs(60)));

/// Returns whether a request of `method` is sent again after its answer of `status`, or after
/// its connection was lost (`None`): after a timeout, a conflict, a server error or a lost
/// connection, when `method` repeats safely, which every method but `POST`, a create, does. A
/// create is not sent again: the next plan finds what it made. A rate limit is waited out by
/// [`retry`] for every method, as the provider made nothing.
pub(crate) fn again(method: &Method, status: Option<u16>) -> bool {
    *method != Method::POST
        && match status {
            Some(408 | 409) | None => true,
            Some(status) => status >= 500,
        }
}

/// A request's attempt that failed, as [`retry`] reads it.
pub(crate) trait Attempt {
    /// Returns the status the provider answered; `None` when no answer was read.
    fn status(&self) -> Option<u16>;

    /// Returns whether the provider answered that the token is rate limited.
    fn is_limited(&self) -> bool;

    /// Returns how long the provider asks to wait before the request is sent again.
    fn after(&self) -> Option<Duration>;

    /// Returns whether the provider answered that what the request names is absent, or not yet
    /// shown as its read lags its write: [`found`] sends it again.
    fn is_absent(&self) -> bool;
}

/// Makes `attempt`, a request of `method`, each write after `pace`'s gap; sends it again after a
/// lost or failed answer as [`again`] says, as [`RETRY`] waits; and after a rate limit, at the
/// wait the provider states or as [`WAITING`] waits, while the wait ends within [`LIMITED`] of
/// the first attempt. Returns the last attempt's outcome: a limit that outlasts [`LIMITED`] is
/// the provider's rate limit.
pub(crate) async fn retry<T, E: Attempt, F: Future<Output = Result<T, E>>>(
    method: &Method,
    pace: &Pace,
    attempt: impl Fn() -> F,
) -> Result<T, E> {
    let attempt = &attempt;
    let paced = move || async move {
        pace.write(method).await;
        attempt().await
    };
    let repeated = move || {
        paced
            .retry(RETRY)
            .when(move |failed: &E| !failed.is_limited() && again(method, failed.status()))
    };
    let deadline = Instant::now() + LIMITED;
    repeated
        .retry(WAITING)
        .when(E::is_limited)
        .adjust(move |failed: &E, backoff| {
            let wait = failed.after().or(backoff)?;
            (Instant::now() + wait <= deadline).then_some(wait)
        })
        .await
}

/// The least time between two writes of one token, and when its last write was sent: what keeps
/// a provider's gap between writes, as GitHub's client does.
#[derive(Debug, Clone, Default)]
pub(crate) struct Pace {
    gap: Duration,
    last: Arc<Mutex<Option<Instant>>>,
}

impl Pace {
    /// Returns the pace of a token whose writes are `gap` apart.
    pub(crate) fn new(gap: Duration) -> Pace {
        Pace {
            gap,
            ..Pace::default()
        }
    }

    /// Waits, when `method` writes, until the gap has passed since the token's last write, and
    /// holds this write as the last.
    async fn write(&self, method: &Method) {
        if *method == Method::GET || self.gap.is_zero() {
            return;
        }
        let mut last = self.last.lock().await;
        if let Some(last) = *last {
            tokio::time::sleep_until(last + self.gap).await;
        }
        *last = Some(Instant::now());
    }
}

/// Returns what `request` answers about an object just made, or under one, sent again as
/// [`SETTLING`] waits while its provider answers what it names absent or not yet shown
/// ([`Attempt::is_absent`]): a provider's read can lag its write. The pass's time limit bounds
/// it.
pub(crate) async fn found<T, E: Attempt, F: Future<Output = Result<T, E>>>(
    request: impl FnMut() -> F,
) -> Result<T, E> {
    request.retry(SETTLING).when(E::is_absent).await
}

/// Returns what `request` answers about a change that names an object its provider has not yet
/// shown to the API the request goes to, sent again as [`SETTLING`] waits while `unseen` says the
/// failure is that: a new service account is not at once visible to the other Google APIs. The
/// pass's time limit bounds it, and any other failure is returned at once.
pub(crate) async fn settled<T, F: Future<Output = Call<T>>>(
    unseen: impl Fn(&Failure) -> bool,
    request: impl FnMut() -> F,
) -> Call<T> {
    request.retry(SETTLING).when(unseen).await
}

/// Installs ring as rustls's default crypto provider once: a service account key's signing
/// takes it.
pub(crate) fn install_ring() {
    static RING: Once = Once::new();
    RING.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Why a resource's change or its account's read failed: refused, by its provider or by locket
/// before any call; absent; rate limited; or with no answer read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// The provider answered no, with its status, code and message; or locket made no call, and
    /// says why.
    #[error("refused: {0}")]
    Refused(String),
    /// The provider answered that the object does not exist.
    #[error("absent: {0}")]
    Absent(String),
    /// The provider answered that the token is rate limited, longer than locket waits.
    #[error("rate limited: {message}")]
    Limited {
        /// How long the provider asked to wait, when it said.
        after: Option<Duration>,
        /// The provider's status and message.
        message: String,
    },
    /// No answer was read, or the provider failed to answer.
    #[error("unknown: {0}")]
    Unknown(String),
    /// The provider accepted the change and holds another value of a field it was sent, or
    /// holds the object under another name: the message names the provider and what it holds.
    #[error("{0}")]
    Kept(String),
}

impl Failure {
    /// Returns the failure of a provider's answer of the error `status`, with `message`: absent
    /// for a 404 or 410, rate limited for a 429, unknown for a timeout or a server error, and
    /// refused for any other.
    pub(crate) fn answered(status: u16, message: String) -> Failure {
        match status {
            404 | 410 => Failure::Absent(message),
            429 => Failure::Limited {
                after: None,
                message,
            },
            408 | 500.. => Failure::Unknown(message),
            _ => Failure::Refused(message),
        }
    }

    /// Returns the failure's message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Failure::Refused(message)
            | Failure::Absent(message)
            | Failure::Limited { message, .. }
            | Failure::Unknown(message)
            | Failure::Kept(message) => message,
        }
    }

    /// Returns the failure, of the same kind, with `message` its message.
    pub(crate) fn map(self, message: impl FnOnce(String) -> String) -> Failure {
        match self {
            Failure::Refused(text) => Failure::Refused(message(text)),
            Failure::Absent(text) => Failure::Absent(message(text)),
            Failure::Limited {
                after,
                message: text,
            } => Failure::Limited {
                after,
                message: message(text),
            },
            Failure::Unknown(text) => Failure::Unknown(message(text)),
            Failure::Kept(text) => Failure::Kept(message(text)),
        }
    }

    /// Returns the failure with `what` before its message, of the same kind.
    pub(crate) fn context(self, what: &str) -> Failure {
        self.map(|message| format!("{what}: {message}"))
    }

    /// Returns how long the provider asked to wait, when the failure is a rate limit.
    fn after(&self) -> Option<Duration> {
        match self {
            Failure::Limited { after, .. } => *after,
            _ => None,
        }
    }

    /// Returns the failure of a request that was sent and never answered: the error without the
    /// request's URL, which may name what only the token should.
    pub(crate) fn sent(error: reqwest::Error) -> Failure {
        Failure::Unknown(error.without_url().to_string())
    }
}

/// A call's result.
pub(crate) type Call<T> = Result<T, Failure>;

/// The paths of the members an answer holds that locket's type of it does not read, as
/// `result[].comment`: a list's element is `[]`.
pub(crate) type Unseen = BTreeSet<String>;

/// Returns the note of `unseen`, the members of a provider's answers locket does not read; none
/// when it is empty.
pub(crate) fn unread(unseen: Unseen) -> Vec<String> {
    if unseen.is_empty() {
        return Vec::new();
    }
    let paths: Vec<String> = unseen.into_iter().collect();
    vec![format!("returns unread fields: {}", paths.join(", "))]
}

/// A provider's answer, read as the members locket reads of it.
pub(crate) trait Answer: DeserializeOwned {
    /// The members the provider documents of the answer that locket reads nothing of: none of
    /// them is reported unread.
    const IGNORED: &'static [&'static str] = &[];

    /// Removes from `value`, the answer, the members [`Answer::IGNORED`] names, and those that
    /// each answer it holds ignores.
    fn ignore(value: &mut Json) {
        without(value, Self::IGNORED);
    }
}

/// A list of answers, each read as `T`.
impl<T: Answer> Answer for Vec<T> {
    fn ignore(value: &mut Json) {
        if let Json::Array(items) = value {
            items.iter_mut().for_each(T::ignore);
        }
    }
}

/// An answer that may be absent, read as `T` when present.
impl<T: Answer> Answer for Option<T> {
    fn ignore(value: &mut Json) {
        T::ignore(value);
    }
}

impl Answer for Json {}

impl Answer for BTreeMap<String, Json> {}

/// Removes the members `names` names from `value`, an object.
pub(crate) fn without(value: &mut Json, names: &[&str]) {
    if let Json::Object(object) = value {
        object.retain(|member, _| !names.contains(&member.as_str()));
    }
}

/// Returns `value`, an answer, read as `T`, with the path of each member that neither `T` reads
/// nor it ignores ([`Answer::ignore`]).
///
/// # Errors
///
/// The value failing to read as `T`.
pub(crate) fn read<T: Answer>(mut value: Json) -> Result<(T, Unseen), serde_json::Error> {
    T::ignore(&mut value);
    parse(value)
}

/// Returns the value `deserializer` holds as `T`, with the path of each member it holds that `T`
/// does not read.
///
/// # Errors
///
/// The value failing to read as `T`.
pub(crate) fn parse<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<(T, Unseen), D::Error> {
    let mut unseen = Unseen::new();
    let value = serde_ignored::deserialize(deserializer, |path| {
        let path = spelled(&path);
        if !path.is_empty() {
            unseen.insert(path);
        }
    })?;
    Ok((value, unseen))
}

/// Returns `path` as [`Unseen`] spells it: members joined by dots, an element as `[]`.
fn spelled(path: &Path<'_>) -> String {
    match path {
        Path::Root => String::new(),
        Path::Seq { parent, .. } => format!("{}[]", spelled(parent)),
        Path::Map { parent, key } => match spelled(parent) {
            parent if parent.is_empty() => key.clone(),
            parent => format!("{parent}.{key}"),
        },
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => spelled(parent),
    }
}

/// A provider's REST API, reached over [`client`]: how its error answers read.
pub(crate) trait Api {
    /// Returns the message of an error answer's `body`.
    fn message(body: &[u8]) -> Option<String>;

    /// Returns whether the error answer of `status` with `body` says the token is rate limited:
    /// a 429.
    fn limited(status: StatusCode, body: &[u8]) -> bool {
        let _ = body;
        status == StatusCode::TOO_MANY_REQUESTS
    }
}

/// A request's attempt that failed: the status of its answer, `None` when none was read; whether
/// it answered what the request names absent or not yet shown; and the failure it stands for.
#[derive(Debug)]
pub(crate) struct Failed {
    status: Option<u16>,
    absent: bool,
    pub(crate) failure: Failure,
}

impl Failed {
    /// Returns the attempt whose answer was never read, as `error`.
    pub(crate) fn sent(error: reqwest::Error) -> Failed {
        Failed {
            status: None,
            absent: false,
            failure: Failure::sent(error),
        }
    }

    /// Returns the attempt answered with `response`, an error of `A`'s API: the failure its
    /// status stands for ([`Failure::answered`]), rate limited where `A` reads it so, at the
    /// wait its `Retry-After` states, with the message `A` reads from the body, prefixed with
    /// the status.
    pub(crate) async fn answered<A: Api>(response: Response) -> Failed {
        let status = response.status();
        let after = retry_after(response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => return Failed::sent(error),
        };
        let text = A::message(&body).unwrap_or_else(|| String::from("no message"));
        let message = format!("{}: {text}", status.as_u16());
        let failure = if A::limited(status, &body) {
            Failure::Limited { after, message }
        } else {
            Failure::answered(status.as_u16(), message)
        };
        Failed {
            status: Some(status.as_u16()),
            absent: matches!(failure, Failure::Absent(_)),
            failure,
        }
    }
}

impl Attempt for Failed {
    fn status(&self) -> Option<u16> {
        self.status
    }

    fn is_limited(&self) -> bool {
        matches!(self.failure, Failure::Limited { .. })
    }

    fn after(&self) -> Option<Duration> {
        self.failure.after()
    }

    fn is_absent(&self) -> bool {
        self.absent
    }
}

/// Sends `request` to `A`'s API, again as [`retry`] says of its method, and reads the answer as
/// `T`, with the paths of its body that `T` does not read. A request that does not build fails
/// as one never answered.
pub(crate) async fn call<A: Api, T: Answer>(request: RequestBuilder) -> Call<(T, Unseen)> {
    let (client, request) = request.build_split();
    let request = request.map_err(Failure::sent)?;
    sent::<A, T>(&client, &request)
        .await
        .map_err(|failed| failed.failure)
}

/// Sends `request` through `client` to `A`'s API, again as [`retry`] says of its method, and
/// reads the answer.
async fn sent<A: Api, T: Answer>(
    client: &reqwest::Client,
    request: &Request,
) -> Result<(T, Unseen), Failed> {
    let attempt = || async {
        let request = request
            .try_clone()
            .expect("a request of a JSON or form body clones");
        let response = client.execute(request).await.map_err(Failed::sent)?;
        answer::<A, T>(response).await
    };
    retry(request.method(), &Pace::default(), attempt).await
}

/// Reads `response`, an answer of `A`'s API: its body as `T` when the status is a success
/// ([`read`]), and otherwise as [`Failed::answered`] reads it.
async fn answer<A: Api, T: Answer>(response: Response) -> Result<(T, Unseen), Failed> {
    let status = response.status();
    if !status.is_success() {
        return Err(Failed::answered::<A>(response).await);
    }
    let body = response.bytes().await.map_err(Failed::sent)?;
    let body: &[u8] = if body.is_empty() { b"null" } else { &body };
    serde_json::from_slice(body)
        .and_then(read)
        .map_err(|error| Failed {
            status: Some(status.as_u16()),
            absent: false,
            failure: Failure::Unknown(format!("{status}: failed to read the answer: {error}")),
        })
}

/// Returns the wait an answer's `Retry-After` states in seconds.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use reqwest::Method;
    use serde::Deserialize;
    use serde_json::json;

    use super::{Attempt, Call, Failure, Pace, Unseen, found, parse, retry, settled};
    use tokio::time::Instant;

    /// An attempt's failure of `status`, rate limited when `limited`, asking `after`.
    #[derive(Debug)]
    struct Answered {
        status: u16,
        limited: bool,
        after: Option<Duration>,
    }

    impl Attempt for Answered {
        fn status(&self) -> Option<u16> {
            Some(self.status)
        }

        fn is_limited(&self) -> bool {
            self.limited
        }

        fn after(&self) -> Option<Duration> {
            self.after
        }

        fn is_absent(&self) -> bool {
            self.status == 404
        }
    }

    // A rate limit is waited out at the wait the provider states, for any method, a create too;
    // a server error is sent again for a method that repeats safely, twice, and never for a
    // create.
    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_is_waited_out_and_a_server_error_sent_again_as_its_method_allows() {
        let calls = Cell::new(0);
        let limited = retry(&Method::POST, &Pace::default(), || async {
            calls.set(calls.get() + 1);
            if calls.get() < 4 {
                Err(Answered {
                    status: 429,
                    limited: true,
                    after: Some(Duration::from_secs(30)),
                })
            } else {
                Ok(())
            }
        })
        .await;
        assert!(limited.is_ok());
        assert_eq!(calls.get(), 4);

        for (method, sent) in [(Method::POST, 1), (Method::PATCH, 3)] {
            let calls = Cell::new(0);
            let failed: Result<(), _> = retry(&method, &Pace::default(), || async {
                calls.set(calls.get() + 1);
                Err(Answered {
                    status: 503,
                    limited: false,
                    after: None,
                })
            })
            .await;
            assert!(failed.is_err());
            assert_eq!(calls.get(), sent, "{method}");
        }
    }

    // A limit whose stated wait ends past the budget is given up at once and is the provider's
    // rate limit, not its refusal.
    #[tokio::test(start_paused = true)]
    async fn a_limit_that_outlasts_the_budget_is_rate_limited() {
        let calls = Cell::new(0);
        let failed: Result<(), _> = retry(&Method::GET, &Pace::default(), || async {
            calls.set(calls.get() + 1);
            Err(Answered {
                status: 429,
                limited: true,
                after: Some(Duration::from_secs(3600)),
            })
        })
        .await;
        assert_eq!(calls.get(), 1);
        assert!(failed.is_err_and(|failed| failed.is_limited()));
        assert_eq!(
            Failure::answered(429, String::from("429: slow down")).to_string(),
            "rate limited: 429: slow down"
        );
        assert!(matches!(
            Failure::answered(404, String::from("404: Not Found")),
            Failure::Absent(_)
        ));
    }

    // A token's writes are its gap apart; its reads are not paced.
    #[tokio::test(start_paused = true)]
    async fn writes_of_one_token_keep_their_gap() {
        let pace = Pace::new(Duration::from_secs(1));
        let start = Instant::now();
        for method in [
            Method::GET,
            Method::GET,
            Method::PATCH,
            Method::DELETE,
            Method::PUT,
        ] {
            let done: Result<(), Answered> =
                retry(&method, &pace.clone(), || async { Ok(()) }).await;
            assert!(done.is_ok());
        }
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    // An object just made and answered absent is read again until it is found; a refusal is
    // answered at once.
    #[tokio::test(start_paused = true)]
    async fn an_object_just_made_is_read_again_while_absent() {
        let answered = |status| Answered {
            status,
            limited: false,
            after: None,
        };
        let calls = Cell::new(0);
        let read = found(|| async {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(answered(404))
            } else {
                Ok("found")
            }
        })
        .await;
        assert!(matches!(read, Ok("found")));
        let calls = Cell::new(0);
        let refused: Result<(), _> = found(|| async {
            calls.set(calls.get() + 1);
            Err(answered(403))
        })
        .await;
        assert!(refused.is_err_and(|refused| refused.status == 403));
        assert_eq!(calls.get(), 1);
    }

    // A change naming an object not yet shown is sent again until it is, within the limit; any
    // other failure is answered at once, and one never shown fails as it was answered.
    #[tokio::test(start_paused = true)]
    async fn a_change_naming_an_unshown_object_is_sent_again_within_the_limit() {
        let unseen = |failure: &Failure| matches!(failure, Failure::Refused(m) if m == "unseen");
        let calls = Cell::new(0);
        let shown = settled(unseen, || async {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(Failure::Refused(String::from("unseen")))
            } else {
                Ok("set")
            }
        })
        .await;
        assert_eq!(shown, Ok("set"));
        assert_eq!(calls.get(), 3);

        let calls = Cell::new(0);
        let started = Instant::now();
        let never: Call<()> = settled(unseen, || async {
            calls.set(calls.get() + 1);
            Err(Failure::Refused(String::from("unseen")))
        })
        .await;
        assert_eq!(never, Err(Failure::Refused(String::from("unseen"))));
        assert!(calls.get() > 3);
        assert!(started.elapsed() <= Duration::from_secs(70));

        let calls = Cell::new(0);
        let other: Call<()> = settled(unseen, || async {
            calls.set(calls.get() + 1);
            Err(Failure::Refused(String::from("denied")))
        })
        .await;
        assert_eq!(other, Err(Failure::Refused(String::from("denied"))));
        assert_eq!(calls.get(), 1);
    }

    // A member the type does not read is named by its path, an element of a list as `[]`.
    #[test]
    fn an_answers_unread_members_are_named_by_their_path() {
        #[derive(Debug, Deserialize)]
        struct Record {
            #[serde(rename = "id")]
            _id: String,
        }
        #[derive(Debug, Deserialize)]
        struct Answer {
            #[serde(rename = "result")]
            _result: Vec<Record>,
        }
        let answer = json!({
            "result": [{ "id": "1", "comment": "a" }, { "id": "2", "tags": [] }],
            "success": true,
        });
        let (_, unseen): (Answer, Unseen) = parse(answer).expect("the answer");
        assert_eq!(
            unseen.into_iter().collect::<Vec<_>>(),
            ["result[].comment", "result[].tags", "success"]
        );
    }
}
