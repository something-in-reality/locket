//! The HTTP client every provider module calls its API with, its bounds and agent, which
//! octocrab's client takes too; the one rule of what is sent again ([`again`], [`send`]); and how
//! an answer becomes a [`Failure`]: a refusal for a status the provider sends of a request it read
//! and declined, and an unknown outcome for a server's error, a timeout or a lost connection.

use std::sync::{Arc, Once};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use reqwest::header::RETRY_AFTER;
use reqwest::{Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;

/// How long one request has to be answered.
pub(crate) const REQUEST: Duration = Duration::from_secs(60);

/// How long one request has to connect.
pub(crate) const CONNECT: Duration = Duration::from_secs(15);

/// The `User-Agent` every request names, which GitHub and Resend require.
pub(crate) const AGENT: &str = concat!("belmont/", env!("CARGO_PKG_VERSION"));

/// Returns the client every provider's calls go through: rustls on ring with the Mozilla roots,
/// each request bounded and naming belmont as its agent.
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
        .user_agent(AGENT)
        .connect_timeout(CONNECT)
        .timeout(REQUEST)
        .build()
        .expect("a client of a preconfigured rustls backend builds")
}

/// How a request is sent again: twice, after half a second doubled per attempt up to eight
/// seconds, with jitter.
pub(crate) const RETRY: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(500))
    .with_max_delay(Duration::from_secs(8))
    .with_max_times(2)
    .with_jitter();

/// The longest `Retry-After` a retry honours.
const RETRY_AFTER_CEILING: Duration = Duration::from_secs(60);

/// Returns whether a request of `method` is sent again after its answer of `status`, or after
/// its connection was lost (`None`): after a rate limit always, as the provider made nothing;
/// after a timeout, a conflict, a server error or a lost connection only when `method` repeats
/// safely, which every method but `POST`, a create, does. A create is not sent again: the next
/// plan finds what it made.
pub(crate) fn again(method: &Method, status: Option<u16>) -> bool {
    let repeats = *method != Method::POST;
    match status {
        Some(429) => true,
        Some(408 | 409) | None => repeats,
        Some(status) => status >= 500 && repeats,
    }
}

/// A request's attempt that [`again`] sends again: its answer, or its lost connection.
enum Unanswered {
    Again(Response),
    Lost(reqwest::Error),
}

/// Sends `request`, of `method`, and again as [`RETRY`] and [`again`] say, after the answer's
/// `Retry-After` when it names one; returns the last answer.
pub(crate) async fn send(
    method: &Method,
    request: RequestBuilder,
) -> Result<Response, reqwest::Error> {
    let attempt = || async {
        let request = request
            .try_clone()
            .expect("a request of a JSON body clones");
        match request.send().await {
            Ok(response) if again(method, Some(response.status().as_u16())) => {
                Err(Unanswered::Again(response))
            }
            Ok(response) => Ok(response),
            Err(error) => Err(Unanswered::Lost(error)),
        }
    };
    let sent = attempt
        .retry(RETRY)
        .when(|unanswered| match unanswered {
            Unanswered::Again(_) => true,
            Unanswered::Lost(_) => again(method, None),
        })
        .adjust(|unanswered, backoff| match unanswered {
            Unanswered::Again(response) => backoff.map(|backoff| {
                let after = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<f64>().ok())
                    .filter(|seconds| seconds.is_finite() && *seconds >= 0.0);
                after.map_or(backoff, |seconds| {
                    Duration::from_secs_f64(seconds).min(RETRY_AFTER_CEILING)
                })
            }),
            Unanswered::Lost(_) => backoff,
        })
        .await;
    match sent {
        Ok(response) | Err(Unanswered::Again(response)) => Ok(response),
        Err(Unanswered::Lost(error)) => Err(error),
    }
}

/// Installs ring as rustls's default crypto provider once: a service account key's signing
/// takes it.
pub(crate) fn install_ring() {
    static RING: Once = Once::new();
    RING.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Why a resource's change failed: refused, by its provider or by belmont before any call, or
/// with no answer read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// The provider answered no, with its status, code and message; or belmont made no call, and
    /// says why.
    #[error("refused: {0}")]
    Refused(String),
    /// No answer was read, or the provider failed to answer.
    #[error("unknown: {0}")]
    Unknown(String),
    /// The provider accepted the change and holds another value of a field it was sent: the
    /// message names the provider and each such field with the value it holds.
    #[error("{0}")]
    Kept(String),
}

impl Failure {
    /// Returns the failure's message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Failure::Refused(message) | Failure::Unknown(message) | Failure::Kept(message) => {
                message
            }
        }
    }

    /// Returns the failure with `what` before its message, of the same kind.
    pub(crate) fn context(self, what: &str) -> Failure {
        match self {
            Failure::Refused(message) => Failure::Refused(format!("{what}: {message}")),
            Failure::Unknown(message) => Failure::Unknown(format!("{what}: {message}")),
            Failure::Kept(message) => Failure::Kept(format!("{what}: {message}")),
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

/// Reads `response`: its body as `T` when the status is a success, and otherwise the failure
/// `message` reads from the body of the error, prefixed with the status: a refusal for a client
/// error, which the provider read and declined, and unknown for a server error.
pub(crate) async fn read<T: DeserializeOwned>(
    response: Result<Response, reqwest::Error>,
    message: impl FnOnce(&[u8]) -> Option<String>,
) -> Call<T> {
    let response = response.map_err(Failure::sent)?;
    let status = response.status();
    let body = response.bytes().await.map_err(Failure::sent)?;
    if status.is_success() {
        let body: &[u8] = if body.is_empty() { b"null" } else { &body };
        return serde_json::from_slice(body)
            .map_err(|error| Failure::Unknown(format!("{status}: reading the answer: {error}")));
    }
    let text = message(&body).unwrap_or_else(|| String::from("no message"));
    let text = format!("{}: {text}", status.as_u16());
    if status.is_server_error() {
        Err(Failure::Unknown(text))
    } else {
        Err(Failure::Refused(text))
    }
}
