//! The HTTP client every provider module calls its API with, and how a call is sent again and
//! fails.
//!
//! - [`client`]: the client, its bounds and agent, which octocrab's client takes too.
//! - [`retry`]: the one loop a request is sent again by: after a rate limit, for as long as the
//!   provider asks within [`LIMITED`], and after a lost or failed answer as [`again`] says.
//! - [`Pace`]: the pace of one token's writes.
//! - [`settled`]: the wait on an object just made, or on what is written under it, while its
//!   provider answers it absent or not yet shown.
//! - [`Failure`]: how a call fails, read from an answer by [`call`], [`Api`] and
//!   [`Failed::answered`].

use std::sync::Arc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, Request, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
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

/// Installs aws-lc-rs, the tree's one provider, as rustls's process default, which the SDKs'
/// clients and a credential's signing take; a default already installed is kept.
pub(crate) fn provider() {
    // An error is a default already installed, which stays.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Returns the client every provider's calls go through: rustls on aws-lc-rs with the Mozilla
/// roots, each request bounded and naming locket as its agent.
pub(crate) fn client() -> reqwest::Client {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    reqwest::Client::builder()
        .tls_backend_preconfigured(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("aws-lc-rs supports rustls's default protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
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
/// second, doubled per attempt up to eight seconds, for a minute in all. [`settled`] reads an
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
    /// shown as its read lags its write, which [`settled`] sends again.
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

/// The least time between two writes of one token, and when its last write was sent.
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

/// Returns what `request` answers, sent again as [`SETTLING`] waits while `unseen` says it failed
/// because the provider has not yet shown the object it names to the API it goes to: a
/// provider's read can lag its write ([`Attempt::is_absent`]), and a new service account is not
/// at once visible to the other Google APIs. The pass's time limit bounds it; any other failure
/// returns at once.
pub(crate) async fn settled<T, E, F: Future<Output = Result<T, E>>>(
    unseen: impl Fn(&E) -> bool,
    request: impl FnMut() -> F,
) -> Result<T, E> {
    request.retry(SETTLING).when(unseen).await
}

/// Why a resource's change or its account's read failed: refused, by its provider or by locket
/// before any call; absent; rate limited; or with no answer read.
///
/// Its message is `refused: `, `absent: `, `rate limited: ` or `unknown: ` and the refusal or the
/// provider's message; a refusal's cause is its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The provider answered no, or locket made no call.
    Refused(Refusal),
    /// The provider answered that the object does not exist.
    Absent(String),
    /// The provider answered that the token is rate limited, longer than locket waits.
    Limited {
        /// How long the provider asked to wait, when it said.
        after: Option<Duration>,
        /// The provider's status and message.
        message: String,
    },
    /// No answer was read, or the provider failed to answer.
    Unknown(String),
    /// The provider accepted the change and holds another value of a field it was sent, or
    /// holds the object under another name: the message names the provider and what it holds.
    Kept(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(refusal) => write!(f, "refused: {refusal}"),
            Failure::Absent(message) => write!(f, "absent: {message}"),
            Failure::Limited { message, .. } => write!(f, "rate limited: {message}"),
            Failure::Unknown(message) => write!(f, "unknown: {message}"),
            Failure::Kept(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Failure {
    /// Returns a refusal's cause, which follows the refusal its message holds.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Failure::Refused(refusal) => std::error::Error::source(refusal),
            Failure::Absent(_)
            | Failure::Limited { .. }
            | Failure::Unknown(_)
            | Failure::Kept(_) => None,
        }
    }
}

/// Why a call is refused: the provider's answer, or the rule by which locket makes no call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The provider answered no, with its status, code and message.
    #[error("{0}")]
    Answered(String),
    /// `accounts/` holds no token of the provider.
    #[error("missing `accounts/{provider}/token.secret`")]
    NoToken {
        /// The provider.
        provider: String,
    },
    /// The provider's token does not open.
    #[error("failed to open the token of `{provider}`")]
    Token {
        /// The provider.
        provider: &'static str,
        /// Why.
        #[source]
        source: Cause,
    },
    /// Google Cloud's token is not a service account's key; the parse's error is left out where
    /// it may quote the key.
    #[error("invalid service account key in the token of `google-cloud`")]
    Key {
        /// Why the credentials' builder refused the key.
        #[source]
        source: Option<Cause>,
    },
    /// The service account's credentials give no token.
    #[error("failed to authenticate")]
    Authenticate {
        /// Why.
        #[source]
        source: Cause,
    },
    /// An SDK's client fails to build.
    #[error("failed to build the `{client}` client")]
    Client {
        /// The client.
        client: &'static str,
        /// Why.
        #[source]
        source: Cause,
    },
    /// An account's file states objects of a kind its provider cannot hold.
    #[error("invalid declared `{kind}`")]
    Declared {
        /// The kind.
        kind: &'static str,
        /// What the file states that the provider cannot hold.
        #[source]
        source: Cause,
    },
    /// A key of a kind is declared twice.
    #[error("`{kind}/{key}` is declared twice")]
    DeclaredTwice {
        /// The kind.
        kind: &'static str,
        /// The key.
        key: String,
    },
    /// The provider lists a key of a kind twice.
    #[error("`{kind}/{key}` is held twice")]
    HeldTwice {
        /// The kind.
        kind: &'static str,
        /// The key.
        key: String,
    },
    /// Another locket marks the declared object.
    #[error("`{key}` is locket `{owner}`'s")]
    Foreign {
        /// The object's key.
        key: String,
        /// The other locket's id, as its mark writes it.
        owner: String,
    },
    /// A kind makes no change of an action.
    #[error("a `{kind}` is not {}", verb(*.action))]
    Unsupported {
        /// The kind.
        kind: &'static str,
        /// The action.
        action: provider::Action,
    },
    /// An object names an account `accounts/` does not hold.
    #[error("`{account}` is no account")]
    NoAccount {
        /// The account, `<provider>/<account>`.
        account: String,
    },
    /// A held object's id names no zone or region.
    #[error("{kind} `{key}` has no location")]
    Unlocated {
        /// The object's kind.
        kind: String,
        /// Its key or name.
        key: String,
    },
    /// The Cloudflare account holds no zone of the name.
    #[error("zone `{zone}` not found")]
    NoZone {
        /// The zone.
        zone: String,
    },
    /// The Cloudflare account holds several zones of the name.
    #[error("duplicate zone `{zone}`: {count} found")]
    Zones {
        /// The zone.
        zone: String,
        /// How many the account holds.
        count: usize,
    },
    /// A zone's file reaches the account's buckets.
    #[error("a zone holds no bucket")]
    ZoneBucket,
    /// The Cloudflare account's file reaches a zone.
    #[error("the Cloudflare account holds no zone")]
    AccountZone,
    /// Cloudflare refuses to delete a bucket that holds objects.
    #[error("bucket `{bucket}` is not empty")]
    NotEmpty {
        /// The bucket.
        bucket: String,
    },
    /// A domain's region is none Resend has.
    #[error("region `{region}` is not Resend's")]
    Region {
        /// The region.
        region: String,
    },
    /// A machine type is of another architecture than its host's system.
    #[error("machine type `{machine_type}` is {held}, not {architecture} of host `{host}`")]
    Architecture {
        /// The machine type.
        machine_type: String,
        /// Its architecture.
        held: String,
        /// The host's.
        architecture: String,
        /// The host.
        host: String,
    },
    /// An image is larger than the disk its host's table states.
    #[error("the image takes {size} GiB, more than its disk of {disk} GiB")]
    Disk {
        /// The image's size, in GiB.
        size: u64,
        /// The disk's, in GiB.
        disk: u64,
    },
    /// An organization exists with its owner, whom locket neither creates nor deletes.
    #[error("organization `{login}` exists with its owner")]
    Organization {
        /// The organization.
        login: String,
    },
    /// A repository is archived and never deleted.
    #[error("repository `{name}` is archived, never deleted")]
    Archived {
        /// The repository.
        name: String,
    },
    /// A held snapshot schedule states no cycle.
    #[error("a schedule states no cycle")]
    Cycle,
    /// A provider of the locket's pool is not one the locket makes.
    #[error("provider `{id}` is not the locket's")]
    Provider {
        /// The provider's id.
        id: String,
    },
    /// A project's number differs from its file's.
    #[error("project `{project}` has the number {held}, not {stated}, which its file states")]
    Number {
        /// The project.
        project: String,
        /// The number Google holds.
        held: u64,
        /// The number its file states.
        stated: u64,
    },
    /// An entry of a firewall's `allowed` names no protocol.
    #[error("invalid `allowed` entry `{entry}`")]
    Allowed {
        /// The entry.
        entry: String,
    },
}

/// Returns the participle of `action` a [`Refusal::Unsupported`] says a kind is not.
fn verb(action: provider::Action) -> &'static str {
    match action {
        provider::Action::Create => "created",
        provider::Action::Update => "set in place",
        provider::Action::Replace => "replaced",
        provider::Action::Delete => "deleted",
    }
}

/// An error a [`Failure`] holds as its source, shared by the failure's clones: two are equal when
/// they are one.
#[derive(Debug, Clone)]
pub struct Cause(Arc<dyn std::error::Error + Send + Sync>);

impl Cause {
    /// Returns the cause `error`.
    pub(crate) fn new(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Cause {
        Cause(Arc::from(error.into()))
    }
}

impl PartialEq for Cause {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Cause {}

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Cause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

impl Failure {
    /// Returns whether the same call can succeed later: one rate limited or with no answer read.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Failure::Limited { .. } | Failure::Unknown(_) => true,
            Failure::Refused(_) | Failure::Absent(_) | Failure::Kept(_) => false,
        }
    }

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
            _ => Failure::Refused(Refusal::Answered(message)),
        }
    }

    /// Returns the failure, of the same kind, with `message` its provider's message; a refusal
    /// locket made is kept.
    pub(crate) fn map(self, message: impl FnOnce(String) -> String) -> Failure {
        match self {
            Failure::Refused(Refusal::Answered(text)) => {
                Failure::Refused(Refusal::Answered(message(text)))
            }
            Failure::Refused(refusal) => Failure::Refused(refusal),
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

    /// Returns the failure with `what` before its provider's message, of the same kind.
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

    /// Returns the failure as the provider interface's error of `what`: unavailable where no
    /// answer was read, refused otherwise.
    pub(crate) fn into_error(self, what: String) -> provider::Error {
        let source = Box::new(self.clone());
        match self {
            Failure::Unknown(_) | Failure::Limited { .. } => {
                provider::Error::Unavailable { what, source }
            }
            Failure::Refused(_) | Failure::Absent(_) | Failure::Kept(_) => {
                provider::Error::Refused { what, source }
            }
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
/// `T`. A request that does not build fails as one never answered.
pub(crate) async fn call<A: Api, T: DeserializeOwned>(request: RequestBuilder) -> Call<T> {
    let (client, request) = request.build_split();
    let request = request.map_err(Failure::sent)?;
    sent::<A, T>(&client, &request)
        .await
        .map_err(|failed| failed.failure)
}

/// Sends `request` through `client` to `A`'s API, again as [`retry`] says of its method, and
/// reads the answer.
async fn sent<A: Api, T: DeserializeOwned>(
    client: &reqwest::Client,
    request: &Request,
) -> Result<T, Failed> {
    let attempt = || async {
        let request = request
            .try_clone()
            .expect("a request of a JSON or form body clones");
        let response = client.execute(request).await.map_err(Failed::sent)?;
        answer::<A, T>(response).await
    };
    retry(request.method(), &Pace::default(), attempt).await
}

/// Reads `response`, an answer of `A`'s API: its body as `T` when the status is a success, and
/// otherwise as [`Failed::answered`] reads it.
async fn answer<A: Api, T: DeserializeOwned>(response: Response) -> Result<T, Failed> {
    let status = response.status();
    if !status.is_success() {
        return Err(Failed::answered::<A>(response).await);
    }
    let body = response.bytes().await.map_err(Failed::sent)?;
    let body: &[u8] = if body.is_empty() { b"null" } else { &body };
    serde_json::from_slice(body).map_err(|error| Failed {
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

    use expect_test::expect;

    use super::{Attempt, Call, Cause, Failure, Pace, Refusal, retry, settled};
    use crate::test_utils::answered;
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

    // A refusal reads `refused: ` and the rule or the provider's answer, its cause in the chain;
    // a provider's message takes the context of the call, and a rule of locket's keeps its own.
    #[test]
    fn refusals_render() {
        let refusals = [
            answered("403: forbidden").context("`zone`"),
            Failure::Refused(Refusal::Foreign {
                key: String::from("TXT/012.dev"),
                owner: String::from("other"),
            })
            .context("`zone`"),
            Failure::Refused(Refusal::Unsupported {
                kind: "organization",
                action: provider::Action::Create,
            }),
            Failure::Refused(Refusal::Token {
                provider: "github",
                source: Cause::new(std::io::Error::other("no key")),
            }),
        ];
        let rendered: Vec<String> = (refusals.iter())
            .map(|refusal| identity::Report::new(refusal).to_string())
            .collect();
        expect![[r#"
            refused: `zone`: 403: forbidden
            refused: `TXT/012.dev` is locket `other`'s
            refused: a `organization` is not created
            refused: failed to open the token of `github`: no key"#]]
        .assert_eq(&rendered.join("\n"));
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

    // A change naming an object not yet shown is sent again until it is, within the limit; any
    // other failure is answered at once, and one never shown fails as it was answered.
    #[tokio::test(start_paused = true)]
    async fn a_change_naming_an_unshown_object_is_sent_again_within_the_limit() {
        let unseen = |failure: &Failure| matches!(failure, Failure::Refused(Refusal::Answered(m)) if m == "unseen");
        let calls = Cell::new(0);
        let shown = settled(unseen, || async {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(answered("unseen"))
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
            Err(answered("unseen"))
        })
        .await;
        assert_eq!(never, Err(answered("unseen")));
        assert!(calls.get() > 3);
        assert!(started.elapsed() <= Duration::from_secs(70));

        let calls = Cell::new(0);
        let other: Call<()> = settled(unseen, || async {
            calls.set(calls.get() + 1);
            Err(answered("denied"))
        })
        .await;
        assert_eq!(other, Err(answered("denied")));
        assert_eq!(calls.get(), 1);
    }
}
