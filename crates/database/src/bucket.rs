//! The locket's bucket, through `object_store`: Google Cloud Storage, reached through the
//! kernel's `edge`, and authorized by a token of this host's `database` that Google's Security
//! Token Service exchanges for an access token.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http_body_util::BodyExt as _;
use kernel::Handle;
use object_store::ObjectStore;
use object_store::client::{
    ClientOptions, CredentialProvider, HttpClient, HttpConnector, HttpError, HttpErrorKind,
    HttpRequest, HttpResponse, HttpResponseBody, HttpService,
};
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use parking_lot::Mutex;
use schema::Name;
use schema::declaration::Bucket;
use serde::Deserialize;

use crate::error::{Error, Result};

/// Google's Security Token Service, which exchanges a host's token for an access token.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// How long before its expiry an access token is exchanged again.
const EARLY: Duration = Duration::from_secs(60);

/// Returns the store of `bucket`, reached through `kernel` with the tokens of `host`'s
/// `database`.
///
/// # Errors
///
/// Returns [`Error::Bucket`] for a bucket whose URL is not `gs://<name>`, that names no audience
/// for `host`, or that `object_store` cannot build.
pub(crate) fn store(bucket: &Bucket, host: &Name, kernel: Handle) -> Result<Arc<dyn ObjectStore>> {
    let name = bucket
        .url
        .strip_prefix("gs://")
        .filter(|name| !name.is_empty());
    let unusable = |source| Error::Bucket {
        url: bucket.url.clone(),
        source,
    };
    let name = name.ok_or_else(|| unusable(None))?;
    let audience = bucket.audiences.get(host).ok_or_else(|| unusable(None))?;
    let credentials = Federated {
        kernel: kernel.clone(),
        audience: audience.clone(),
        cached: Mutex::new(None),
    };
    let store = GoogleCloudStorageBuilder::new()
        .with_bucket_name(name)
        .with_http_connector(Connector(kernel))
        .with_credentials(Arc::new(credentials))
        .build()
        .map_err(|error| unusable(Some(error)))?;
    Ok(Arc::new(store))
}

/// The kernel's `edge`, as `object_store` connects to it.
struct Connector(Handle);

impl std::fmt::Debug for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connector")
    }
}

impl HttpConnector for Connector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(Sender(self.0.clone())))
    }
}

/// The kernel's `edge`, as `object_store` sends a request through it.
struct Sender(Handle);

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sender")
    }
}

#[async_trait::async_trait]
impl HttpService for Sender {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        send(&self.0, request).await
    }
}

/// Sends `request` to the internet through `kernel`'s `edge`, and returns the response, whose
/// body a task reads from the one `edge` returned.
async fn send(kernel: &Handle, request: HttpRequest) -> Result<HttpResponse, HttpError> {
    let request = request.map(|body| {
        let body =
            body.map_err(|error| wasmtime_wasi_http::Error::InternalError(Some(error.to_string())));
        body.boxed_unsync()
    });
    let response = kernel.fetch(request).await.map_err(failed)?;
    let (parts, mut body) = response.into_parts();
    let (frames, received) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        while let Some(frame) = body.frame().await {
            if frames.send(frame.map_err(failed)).await.is_err() {
                return;
            }
        }
    });
    Ok(http::Response::from_parts(
        parts,
        HttpResponseBody::new(Received(received)),
    ))
}

/// A response's body, as the frames a task reads from the response `edge` returned.
struct Received(tokio::sync::mpsc::Receiver<Result<http_body::Frame<Bytes>, HttpError>>);

impl http_body::Body for Received {
    type Data = Bytes;
    type Error = HttpError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, HttpError>>> {
        self.0.poll_recv(cx)
    }
}

/// Returns the error of a request that `edge` did not complete as the kind of error that
/// `object_store` decides retries by: a failed connection is retried, a request that timed out
/// is retried if it is idempotent, and no other failure is retried.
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

/// The access token of this host's `database`, exchanged at Google for its own token.
struct Federated {
    kernel: Handle,
    /// The audience of the host's token, which the exchange admits.
    audience: String,
    /// The access token, and when it expires on the kernel's clock.
    cached: Mutex<Option<(Arc<GcpCredential>, SystemTime)>>,
}

impl std::fmt::Debug for Federated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Federated")
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

/// The exchange's answer.
#[derive(Deserialize)]
struct Exchanged {
    access_token: String,
    expires_in: u64,
}

#[async_trait::async_trait]
impl CredentialProvider for Federated {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> {
        let now = self.kernel.now();
        if let Some((credential, expires)) = &*self.cached.lock()
            && now + EARLY < *expires
        {
            return Ok(Arc::clone(credential));
        }
        let failed = |error: String| object_store::Error::Generic {
            store: "GCS",
            source: error.into(),
        };
        let token = self
            .kernel
            .token(&self.audience)
            .map_err(|error| failed(error.to_string()))?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            )
            .append_pair("audience", &self.audience)
            .append_pair(
                "scope",
                "https://www.googleapis.com/auth/devstorage.read_write",
            )
            .append_pair(
                "requested_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            )
            .append_pair("subject_token_type", "urn:ietf:params:oauth:token-type:jwt")
            .append_pair("subject_token", &token)
            .finish();
        let request = http::Request::post(EXCHANGE)
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(Bytes::from(form).into())
            .map_err(|error| failed(error.to_string()))?;
        let response = send(&self.kernel, request)
            .await
            .map_err(|error| failed(error.to_string()))?;
        let status = response.status();
        let body = response
            .into_body()
            .bytes()
            .await
            .map_err(|error| failed(error.to_string()))?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            return Err(failed(format!("token exchange answered {status}: {text}")));
        }
        let exchanged: Exchanged =
            serde_json::from_slice(&body).map_err(|error| failed(error.to_string()))?;
        let credential = Arc::new(GcpCredential {
            bearer: exchanged.access_token,
        });
        let expires = now + Duration::from_secs(exchanged.expires_in);
        *self.cached.lock() = Some((Arc::clone(&credential), expires));
        Ok(credential)
    }
}
