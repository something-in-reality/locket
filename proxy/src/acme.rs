//! ACME (RFC 8555) on the proxy: ordering a hostname's certificate with the TLS-ALPN-01 challenge (RFC
//! 8737), and answering that challenge.
//!
//! The account's key and each hostname's are derived by the command and sealed to the proxy, so no key is
//! generated on a host.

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

/// The setting that holds the URL of the ACME directory.
pub(crate) const DIRECTORY: &str = "directory";

/// The waits between two polls of an order that the CA has not validated yet, for five minutes in all.
const ORDER_POLLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(15))
    .without_max_times()
    .with_total_delay(Some(Duration::from_secs(5 * 60)));

/// The waits between two polls of a validated order for its certificate, for five minutes in all.
const CERTIFICATE_POLLS: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(15))
    .with_max_times(20);

/// The longest that the CA's TLS-ALPN-01 handshake takes.
const HANDSHAKE: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("ACME request failed")]
    Acme(#[from] instant_acme::Error),
    #[error("failed to sign")]
    Signing(#[from] rcgen::Error),
    #[error("the ACME account key is not PKCS #8 in PEM")]
    Unkeyed(#[source] rustls::pki_types::pem::Error),
    #[error("no TLS-ALPN-01 challenge for `{0}`")]
    Unchallenged(Hostname),
    #[error("the authorization of `{name}` is {status:?}")]
    Unauthorized {
        name: Hostname,
        status: AuthorizationStatus,
    },
    /// The order became invalid, or did not end within its polls.
    #[error("the order of `{0}` did not end with a certificate")]
    Unissued(Hostname),
}

/// Returns the account at `directory` of the key in `pem`, created if the CA has none of it.
pub(crate) async fn account(directory: &str, pem: &[u8]) -> Result<Account, Error> {
    let der = PrivatePkcs8KeyDer::from_pem_slice(pem).map_err(Error::Unkeyed)?;
    let key = instant_acme::Key::from_pkcs8_der(der.clone_key())?;
    let (account, _) = Account::builder_with_http(Box::new(Http))
        .create_from_key((key, PrivateKeyDer::Pkcs8(der)), directory.to_owned())
        .await?;
    Ok(account)
}

/// Orders the certificate of `name`, whose key is `key`, answering its challenge meanwhile, and returns its
/// chain as PEM.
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

/// The challenge of a hostname, answered while this lives.
struct Answering(Hostname);

impl Drop for Answering {
    fn drop(&mut self) {
        state::challenge(&self.0, None);
    }
}

/// Returns the TLS-ALPN-01 response for `name`: a certificate signed by its own key, with the
/// `acmeIdentifier` extension of `digest`, that of the key authorization.
fn response(name: &Hostname, key: &Key, digest: &[u8]) -> Result<CertifiedKey, rcgen::Error> {
    let mut params = CertificateParams::new(vec![name.to_string()])?;
    params.distinguished_name = DistinguishedName::new();
    params.custom_extensions = vec![CustomExtension::new_acme_identifier(digest)];
    let certificate = params.self_signed(&key.pair)?;
    Ok(CertifiedKey::new(
        vec![certificate.der().clone()],
        Arc::clone(&key.signing),
    ))
}

/// Answers the TLS-ALPN-01 challenge that `io` carries, with the response of the hostname that it names,
/// then closes the connection.
pub(crate) async fn respond<T: AsyncRead + AsyncWrite + Unpin>(io: T) -> io::Result<()> {
    static CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| state::server(state::Challenges, vec![ACME_TLS.to_vec()]));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(config));
    let accepted = crate::io::within(HANDSHAKE, acceptor.accept(io)).await;
    let mut tls = accepted.ok_or(io::ErrorKind::TimedOut)??;
    // The CA may close first, once it has read the certificate.
    drop(tls.shutdown().await);
    Ok(())
}

/// instant-acme's HTTP client: [`out::fetch`](crate::out::fetch), run as a task of the component, since
/// instant-acme wants a future that is `Send`.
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
