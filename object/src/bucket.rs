//! A host's objects in a vendor's bucket: Cloud Storage, reached with an access token Google's
//! Security Token Service exchanges for an OIDC ID token of the host's `object` (workload
//! identity federation, RFC 8693).
//!
//! Every request, the store's and the exchange's, is sent through the kernel's sender, as a
//! component's `wasi:http/client` request is ([`Kernel::send`]): `object_store`'s
//! [`HttpConnector`] is [`Sender`]. `object_store`'s Cloud Storage builder reads no
//! `external_account` credential, so the exchange is a [`CredentialProvider`] of its own: it asks
//! its kernel for a token for the bucket's audience, exchanges it, and holds the access token
//! until a minute before it expires.

use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Method};
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt as _;
use object_store::client::{
    ClientOptions, HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse,
    HttpResponseBody, HttpService,
};
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use object_store::{CredentialProvider, ObjectStore};
use schema::declaration::Objects;
use serde::Deserialize;
use wasmtime_wasi_http::WasiBody;

use crate::{Kernel, lock};

/// Google's Security Token Service: RFC 8693's token exchange.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// The scope of the access token: Cloud Storage's, read and written.
const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// How long before its expiry an access token is exchanged again.
const EARLY: Duration = Duration::from_secs(60);

/// Returns the store of the bucket `objects` states, reached through `kernel`'s sender with
/// tokens of `kernel`'s `object`.
///
/// # Errors
///
/// Returns `object_store`'s error where the bucket's URL is no bucket of a vendor it reaches.
pub(crate) fn store(
    objects: &Objects,
    kernel: Arc<dyn Kernel>,
) -> object_store::Result<Arc<dyn ObjectStore>> {
    let sender = Sender(kernel.clone());
    let exchange = Exchange {
        kernel,
        audience: objects.audience.clone(),
        client: HttpClient::new(sender.clone()),
        held: Mutex::new(None),
    };
    let store = GoogleCloudStorageBuilder::new()
        .with_url(&objects.url)
        .with_http_connector(sender)
        .with_credentials(Arc::new(exchange))
        .build()?;
    Ok(Arc::new(store))
}

/// The kernel's sender, as `object_store` sends through it.
#[derive(Clone)]
struct Sender(Arc<dyn Kernel>);

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Sender").finish_non_exhaustive()
    }
}

impl HttpConnector for Sender {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.clone()))
    }
}

#[async_trait::async_trait]
impl HttpService for Sender {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let request = request.map(|body| {
            body.map_err(|error| wasmtime_wasi_http::Error::InternalError(Some(error.to_string())))
                .boxed_unsync()
        });
        let response = self.0.send(request).await.map_err(failed)?;
        Ok(response.map(|body| HttpResponseBody::new(Shared(Mutex::new(body)))))
    }
}

/// Returns the failure of a request the kernel's sender did not answer, as `object_store`
/// retries it: a connection that failed is retried, a request that timed out is where it is
/// idempotent, and nothing else is.
fn failed(error: wasmtime_wasi_http::Error) -> HttpError {
    use wasmtime_wasi_http::Error;

    let kind = match &error {
        Error::Connect(_)
        | Error::DnsTimeout
        | Error::DnsError { .. }
        | Error::DestinationUnavailable
        | Error::ConnectionRefused
        | Error::ConnectionTimeout => HttpErrorKind::Connect,
        Error::ConnectionReadTimeout
        | Error::ConnectionWriteTimeout
        | Error::HttpResponseTimeout => HttpErrorKind::Timeout,
        Error::ConnectionTerminated | Error::HttpResponseIncomplete => HttpErrorKind::Interrupted,
        _ => HttpErrorKind::Request,
    };
    HttpError::new(kind, error)
}

/// A response's body, which `object_store` holds as [`Sync`]: its frames are polled through
/// `&mut`, and the lock is taken only to read its state.
struct Shared(Mutex<WasiBody>);

impl Body for Shared {
    type Data = Bytes;
    type Error = HttpError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, HttpError>>> {
        let body = self.get_mut().0.get_mut();
        let body = body.unwrap_or_else(std::sync::PoisonError::into_inner);
        Pin::new(body)
            .poll_frame(cx)
            .map(|frame| frame.map(|frame| frame.map_err(failed)))
    }

    fn is_end_stream(&self) -> bool {
        lock(&self.0).is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        lock(&self.0).size_hint()
    }
}

/// The exchange of the host's tokens for Cloud Storage's access tokens.
struct Exchange {
    kernel: Arc<dyn Kernel>,
    /// The audience of the workload identity pool's provider.
    audience: String,
    /// The kernel's sender.
    client: HttpClient,
    /// The access token held, and when it is exchanged again, by the kernel's monotonic clock.
    held: Mutex<Option<(Arc<GcpCredential>, Duration)>>,
}

impl fmt::Debug for Exchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exchange")
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

/// What the exchange answers.
#[derive(Deserialize)]
struct Exchanged {
    access_token: String,
    expires_in: u64,
}

/// Why an exchange failed.
#[derive(Debug, thiserror::Error)]
enum Refused {
    /// The request was not answered.
    #[error("the token exchange failed")]
    Sent(#[source] HttpError),
    /// The exchange answered a status other than success.
    #[error("the token exchange answered {0}")]
    Status(http::StatusCode),
    /// The exchange's answer is not an access token.
    #[error("the token exchange's answer does not decode")]
    Decode(#[source] serde_json::Error),
    /// The kernel issues the host no token.
    #[error("the host's token is not issued")]
    Unissued(#[source] schema::Error),
}

impl Exchange {
    /// Exchanges a token of the host's for an access token, and returns it with when it is
    /// exchanged again.
    async fn exchange(&self) -> Result<(Arc<GcpCredential>, Duration), Refused> {
        let token = self.kernel.token(&self.audience).map_err(Refused::Unissued)?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("audience", self.audience.as_str()),
                ("scope", SCOPE),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
                ("subject_token", token.as_str()),
            ])
            .finish();
        let mut request = HttpRequest::new(form.into());
        *request.method_mut() = Method::POST;
        *request.uri_mut() = http::Uri::from_static(EXCHANGE);
        let form = HeaderValue::from_static("application/x-www-form-urlencoded");
        request.headers_mut().insert(CONTENT_TYPE, form);
        let answered = self.client.execute(request).await.map_err(Refused::Sent)?;
        if !answered.status().is_success() {
            return Err(Refused::Status(answered.status()));
        }
        let body = answered.into_body().bytes().await.map_err(Refused::Sent)?;
        let exchanged: Exchanged = serde_json::from_slice(&body).map_err(Refused::Decode)?;
        let lasts = Duration::from_secs(exchanged.expires_in).saturating_sub(EARLY);
        let credential = Arc::new(GcpCredential {
            bearer: exchanged.access_token,
        });
        Ok((credential, self.kernel.now() + lasts))
    }
}

#[async_trait::async_trait]
impl CredentialProvider for Exchange {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> {
        if let Some((credential, until)) = lock(&self.held).as_ref()
            && self.kernel.now() < *until
        {
            return Ok(credential.clone());
        }
        let (credential, until) =
            self.exchange()
                .await
                .map_err(|error| object_store::Error::Generic {
                    store: "GCS",
                    source: Box::new(error),
                })?;
        *lock(&self.held) = Some((credential.clone(), until));
        Ok(credential)
    }
}
