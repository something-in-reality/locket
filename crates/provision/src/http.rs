//! The HTTP client every provider module calls its API with, its bounds and agent, which
//! octocrab's client takes too, and how an answer becomes an [`Outcome`]: a refusal for a status
//! the provider sends of a request it read and declined, and an unknown outcome for a server's
//! error, a timeout or a lost connection.

use std::fmt;
use std::sync::{Arc, Once};
use std::time::Duration;

use reqwest::Response;
use serde::de::DeserializeOwned;

use crate::record::Outcome;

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

/// Installs ring as rustls's default crypto provider once: Google's clients and a service
/// account key's signing take it.
pub(crate) fn install_ring() {
    static RING: Once = Once::new();
    RING.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// A call that did not succeed: the provider's refusal, or no answer read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The provider answered no: its status, code and message.
    Refused(String),
    /// No answer was read, or the provider failed to answer.
    Unknown(String),
}

impl Failure {
    /// Returns the outcome a `Provision` records of the failure.
    pub(crate) fn outcome(self) -> Outcome {
        match self {
            Failure::Refused(message) => Outcome::Refused(message),
            Failure::Unknown(message) => Outcome::Unknown(message),
        }
    }

    /// Returns the failure's message.
    pub(crate) fn message(&self) -> &str {
        match self {
            Failure::Refused(message) | Failure::Unknown(message) => message,
        }
    }

    /// Returns the failure of a request that was sent and never answered: the error without the
    /// request's URL, which may name what only the token should.
    pub(crate) fn sent(error: reqwest::Error) -> Failure {
        Failure::Unknown(error.without_url().to_string())
    }
}

impl fmt::Display for Failure {
    /// Writes `refused: <message>` or `unknown: <message>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(message) => write!(f, "refused: {message}"),
            Failure::Unknown(message) => write!(f, "unknown: {message}"),
        }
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
