//! A host's objects in a vendor's bucket: Cloud Storage, reached with an access token Google's
//! Security Token Service exchanges for an OIDC ID token of the host's `object` (workload
//! identity federation, RFC 8693).
//!
//! `object_store`'s Cloud Storage builder reads no `external_account` credential, so the exchange
//! is a [`CredentialProvider`] of its own: it asks its kernel for a token for the bucket's
//! audience, exchanges it, and holds the access token until a minute before it expires.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use object_store::{CredentialProvider, ObjectStore};
use schema::declaration::Objects;
use serde::Deserialize;

use crate::{Kernel, lock};

/// Google's Security Token Service: RFC 8693's token exchange.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// The scope of the access token: Cloud Storage's, read and written.
const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// How long before its expiry an access token is exchanged again.
const EARLY: Duration = Duration::from_secs(60);

/// Returns the store of the bucket `objects` states, reached with tokens of `kernel`'s `object`.
///
/// # Errors
///
/// Returns `object_store`'s error where the bucket's URL is no bucket of a vendor it reaches.
pub(crate) fn store(
    objects: &Objects,
    kernel: Arc<dyn Kernel>,
) -> object_store::Result<Arc<dyn ObjectStore>> {
    let exchange = Exchange {
        kernel,
        audience: objects.audience.clone(),
        client: reqwest::Client::new(),
        held: Mutex::new(None),
    };
    let store = GoogleCloudStorageBuilder::new()
        .with_url(&objects.url)
        .with_credentials(Arc::new(exchange))
        .build()?;
    Ok(Arc::new(store))
}

/// The exchange of the host's tokens for Cloud Storage's access tokens.
struct Exchange {
    kernel: Arc<dyn Kernel>,
    /// The audience of the workload identity pool's provider.
    audience: String,
    client: reqwest::Client,
    /// The access token held, and when it is exchanged again.
    held: Mutex<Option<(Arc<GcpCredential>, Instant)>>,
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

impl Exchange {
    /// Exchanges a token of the host's for an access token, and returns it with when it is
    /// exchanged again.
    async fn exchange(&self) -> Result<(Arc<GcpCredential>, Instant), reqwest::Error> {
        let token = self.kernel.token(&self.audience);
        let form = [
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
        ];
        let answered = self.client.post(EXCHANGE).form(&form).send().await?;
        let exchanged: Exchanged = answered.error_for_status()?.json().await?;
        let lasts = Duration::from_secs(exchanged.expires_in).saturating_sub(EARLY);
        let credential = Arc::new(GcpCredential {
            bearer: exchanged.access_token,
        });
        Ok((credential, Instant::now() + lasts))
    }
}

#[async_trait::async_trait]
impl CredentialProvider for Exchange {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> {
        if let Some((credential, until)) = lock(&self.held).as_ref()
            && Instant::now() < *until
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
