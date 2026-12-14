//! The locket's bucket, through `object_store`: Google Cloud Storage, reached with the kernel's
//! HTTP sender, and authorized by a token of this host's `database` that Google's Security Token
//! Service exchanges for an access token.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use object_store::ObjectStore;
use object_store::client::{
    ClientOptions, CredentialProvider, HttpClient, HttpConnector, HttpError, HttpRequest,
    HttpResponse, HttpService,
};
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use parking_lot::Mutex;
use schema::declaration::Bucket;
use serde::Deserialize;

use crate::Kernel;
use crate::error::{Error, Result};

/// Google's Security Token Service, which exchanges a host's token for an access token.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// How long before its expiry an access token is exchanged again.
const EARLY: Duration = Duration::from_secs(60);

/// Returns the store of `bucket`, reached through `kernel`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a bucket whose URL is not `gs://<name>`.
pub(crate) fn store(bucket: &Bucket, kernel: Arc<dyn Kernel>) -> Result<Arc<dyn ObjectStore>> {
    let name = bucket
        .url
        .strip_prefix("gs://")
        .filter(|name| !name.is_empty());
    let name = name.ok_or_else(|| Error::Invalid(format!("unknown bucket `{}`", bucket.url)))?;
    let credentials = Federated {
        kernel: Arc::clone(&kernel),
        audience: bucket.audience.clone(),
        held: Mutex::new(None),
    };
    let store = GoogleCloudStorageBuilder::new()
        .with_bucket_name(name)
        .with_http_connector(Connector(kernel))
        .with_credentials(Arc::new(credentials))
        .build()
        .map_err(|error| Error::Invalid(format!("bucket `{}`: {error}", bucket.url)))?;
    Ok(Arc::new(store))
}

/// The kernel's HTTP sender, as `object_store` connects to it.
struct Connector(Arc<dyn Kernel>);

impl std::fmt::Debug for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Connector")
    }
}

impl HttpConnector for Connector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(Sender(Arc::clone(&self.0))))
    }
}

/// The kernel's HTTP sender, as `object_store` sends a request through it.
struct Sender(Arc<dyn Kernel>);

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sender")
    }
}

#[async_trait::async_trait]
impl HttpService for Sender {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.0.http(request).await
    }
}

/// The access token of this host's `database`, exchanged at Google for its own token.
struct Federated {
    kernel: Arc<dyn Kernel>,
    /// The audience of the host's token, which the exchange admits.
    audience: String,
    /// The access token, and when it expires on the kernel's clock.
    held: Mutex<Option<(Arc<GcpCredential>, Duration)>>,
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
        if let Some((credential, expires)) = &*self.held.lock()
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
        let response = self
            .kernel
            .http(request)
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
        *self.held.lock() = Some((Arc::clone(&credential), expires));
        Ok(credential)
    }
}
