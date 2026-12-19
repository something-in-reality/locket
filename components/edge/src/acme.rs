//! ACME (RFC 8555) on the orderer: ordering a hostname's certificate for its derived key with the
//! TLS-ALPN-01 challenge (RFC 8737), and answering that challenge.
//!
//! The orderer's account key is the item [`ACCOUNT_KEY`], derived from the locket's key by the
//! command and sealed to the orderer alone; the directory is the setting [`DIRECTORY`]. Its
//! requests go out through the edge's own [`out::fetch`](crate::out::fetch). While an order is in
//! progress, the challenge's response is a certificate signed by the hostname's own key, so no key
//! is generated on a host; any edge that receives the CA's connection carries it here.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use backon::{BackoffBuilder as _, ConstantBuilder, ExponentialBuilder};
use bytes::Bytes;
use futures::channel::oneshot;
use http::{Request, Response};
use http_body_util::{BodyExt as _, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, NewOrder, OrderStatus,
};
use locket::schema::Hostname;
use rcgen::{CertificateParams, CustomExtension, DistinguishedName};
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use crate::certificates::Key;
use crate::hello::ACME_TLS;
use crate::state;

/// The item that holds the orderer's ACME account key, as PKCS #8 in PEM.
pub(crate) const ACCOUNT_KEY: &str = "account-key";

/// The setting that holds the URL of the ACME directory.
pub(crate) const DIRECTORY: &str = "directory";

/// The waits between two polls of an order whose challenge the CA has not validated yet: a
/// second, doubled with each poll up to fifteen seconds, for five minutes in all. An order still
/// pending then is unissued.
pub(crate) const ORDER_POLLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(15))
    .without_max_times()
    .with_total_delay(Some(Duration::from_secs(5 * 60)));

/// The waits between two polls of an order for its certificate: fifteen seconds, twenty times.
/// An order with no certificate then is unissued.
pub(crate) const CERTIFICATE_POLLS: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(15))
    .with_max_times(20);

/// The longest the CA's TLS-ALPN-01 handshake takes.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Why an order ended without a certificate.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The CA refused a request, or did not answer.
    #[error("ACME request failed")]
    Acme(#[from] instant_acme::Error),
    /// The response to the challenge, or the request for the certificate, could not be created.
    #[error("failed to sign")]
    Signing(#[from] rcgen::Error),
    /// The account key's item holds no PKCS #8 key in PEM.
    #[error("the ACME account key is not PKCS #8 in PEM")]
    Unkeyed(#[source] rustls::pki_types::pem::Error),
    /// The CA offers no TLS-ALPN-01 challenge for the hostname.
    #[error("no TLS-ALPN-01 challenge for `{0}`")]
    Unchallenged(Hostname),
    /// The hostname's authorization ended without the account being authorized.
    #[error("the authorization of `{name}` is {status:?}")]
    Unauthorized {
        /// The hostname.
        name: Hostname,
        /// The authorization's status.
        status: AuthorizationStatus,
    },
    /// The order became invalid, or did not end within the waits of [`ORDER_POLLS`] and
    /// [`CERTIFICATE_POLLS`].
    #[error("the order of `{0}` did not end with a certificate")]
    Unissued(Hostname),
}

/// Returns the orderer's ACME account at `directory`, created from the account key in `pem` if the
/// CA has none of it.
///
/// # Errors
///
/// Returns [`Error::Unkeyed`] if `pem` holds no PKCS #8 key, and [`Error::Acme`] if the CA refuses
/// the account.
pub(crate) async fn account(directory: &str, pem: &[u8]) -> Result<Account, Error> {
    let der = PrivatePkcs8KeyDer::from_pem_slice(pem).map_err(Error::Unkeyed)?;
    let key = instant_acme::Key::from_pkcs8_der(der.clone_key())?;
    let (account, _) = Account::builder_with_http(Box::new(Http))
        .create_from_key((key, PrivateKeyDer::Pkcs8(der)), directory.to_owned())
        .await?;
    Ok(account)
}

/// Orders the certificate of `name`, whose key is `key`, as `account`, answering its challenge
/// while the order is in progress, and returns its chain as PEM.
///
/// # Errors
///
/// Returns [`Error`] for the step that failed.
pub(crate) async fn order(account: &Account, name: &Hostname, key: &Key) -> Result<String, Error> {
    let answering = Answering(name.clone());
    let identifiers = [Identifier::Dns(name.to_string())];
    let mut order = account.new_order(&NewOrder::new(&identifiers)).await?;
    {
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            match authorization.status {
                AuthorizationStatus::Pending => {}
                AuthorizationStatus::Valid => continue,
                status => {
                    return Err(Error::Unauthorized {
                        name: name.clone(),
                        status,
                    });
                }
            }
            let mut challenge = (authorization.challenge(ChallengeType::TlsAlpn01))
                .ok_or_else(|| Error::Unchallenged(name.clone()))?;
            let digest = challenge.key_authorization().digest();
            state::challenge(name, Some(Arc::new(response(name, key, digest.as_ref())?)));
            challenge.set_ready().await?;
        }
    }
    let unissued = || Error::Unissued(name.clone());
    let mut polls = ORDER_POLLS.build();
    loop {
        match order.refresh().await?.status {
            OrderStatus::Ready => break,
            OrderStatus::Pending => locket::sleep(polls.next().ok_or_else(unissued)?).await,
            OrderStatus::Invalid | OrderStatus::Valid | OrderStatus::Processing => {
                return Err(unissued());
            }
        }
    }
    drop(answering);
    let mut params = CertificateParams::new(vec![name.to_string()])?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params.serialize_request(&key.pair)?;
    order.finalize_csr(csr.der()).await?;
    let mut polls = CERTIFICATE_POLLS.build();
    loop {
        if let Some(chain) = order.certificate().await? {
            return Ok(chain);
        }
        locket::sleep(polls.next().ok_or_else(unissued)?).await;
    }
}

/// The challenge of a hostname answered while it lives.
struct Answering(Hostname);

impl Drop for Answering {
    fn drop(&mut self) {
        state::challenge(&self.0, None);
    }
}

/// Returns the TLS-ALPN-01 response for `name`: a certificate of `name` alone, signed by `key`,
/// with the `acmeIdentifier` extension of `digest`, the SHA-256 of the key authorization.
///
/// # Errors
///
/// Returns rcgen's error if the certificate cannot be created.
pub(crate) fn response(
    name: &Hostname,
    key: &Key,
    digest: &[u8],
) -> Result<CertifiedKey, rcgen::Error> {
    let mut params = CertificateParams::new(vec![name.to_string()])?;
    params.distinguished_name = DistinguishedName::new();
    params.custom_extensions = vec![CustomExtension::new_acme_identifier(digest)];
    let certificate = params.self_signed(&key.pair)?;
    Ok(CertifiedKey::new(
        vec![certificate.der().clone()],
        Arc::clone(&key.signing),
    ))
}

/// Answers the TLS-ALPN-01 challenge that `io` carries: completes the handshake with the response
/// of the hostname its ClientHello names, then closes the connection.
///
/// # Errors
///
/// Returns the handshake's error, which includes a hostname with no order in progress.
pub(crate) async fn respond<T: AsyncRead + AsyncWrite + Unpin>(io: T) -> io::Result<()> {
    static CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports the default versions")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(state::Challenges));
        config.alpn_protocols = vec![ACME_TLS.to_vec()];
        Arc::new(config)
    });
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(config));
    let accepted = crate::io::within(HANDSHAKE, acceptor.accept(io)).await;
    let mut tls = accepted.ok_or(io::ErrorKind::TimedOut)??;
    // The CA may close first, once it has read the certificate.
    drop(tls.shutdown().await);
    Ok(())
}

/// instant-acme's HTTP client: the edge's own [`out::fetch`](crate::out::fetch), run as a task of
/// the component, whose response is sent back whole.
struct Http;

impl HttpClient for Http {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let (sender, received) = oneshot::channel();
        wit_bindgen::spawn_local(async move {
            let response = async {
                let response = crate::out::fetch(request).await?;
                let (parts, body) = response.into_parts();
                let body = body.collect().await;
                let body =
                    body.map_err(|_| wasip3::http::types::ErrorCode::ConnectionTerminated)?;
                Ok(Response::from_parts(parts, Full::new(body.to_bytes())))
            };
            let response: Result<_, wasip3::http::types::ErrorCode> = response.await;
            drop(sender.send(response));
        });
        Box::pin(async move {
            let response = received
                .await
                .map_err(|_| instant_acme::Error::Str("the request was dropped"))?;
            let response = response.map_err(|code| instant_acme::Error::Other(Box::new(code)))?;
            Ok(BytesResponse::from(response))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_still_pending_after_five_minutes_is_unissued() {
        let waited: Duration = ORDER_POLLS.build().sum();
        assert_eq!(waited, Duration::from_secs(5 * 60));
    }

    #[test]
    fn an_order_without_its_certificate_after_five_minutes_is_unissued() {
        let waited: Duration = CERTIFICATE_POLLS.build().sum();
        assert_eq!(waited, Duration::from_secs(5 * 60));
    }
}
