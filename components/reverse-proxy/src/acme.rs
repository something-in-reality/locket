//! ACME (RFC 8555) using instant-acme, with requests sent through `wasi:http/client`
//! (`locket::http`) and authorizations completed by TLS-ALPN-01 (RFC 8737).
//!
//! An order is begun ([`Acme::order`]), its challenge digest is published so that every edge can
//! respond to the challenge, and then the order is finished ([`Pending::finish`]).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use futures::channel::oneshot;
use http_body_util::{BodyExt as _, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, NewOrder, Order, OrderStatus,
};
use locket::http as client;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::{Error, order as failed};

/// How long to wait between two polls of an order.
const POLL: Duration = Duration::from_secs(1);

/// The transport for instant-acme, over `wasi:http/client`.
///
/// instant-acme requires a `Send` future, and a component's request is not `Send`, so the request
/// runs as a separate task of the component and the future waits for its response.
#[derive(Debug)]
struct Transport;

impl HttpClient for Transport {
    fn request(
        &self,
        request: http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let (sender, receiver) = oneshot::channel();
        wit_bindgen::spawn_local(async move {
            let _ = sender.send(send(request).await);
        });
        Box::pin(async move {
            let ended = || instant_acme::Error::Str("request ended without a response");
            receiver.await.map_err(|_| ended())?
        })
    }
}

/// Sends `request` through `wasi:http/client`, and returns the response with its entire body.
async fn send(
    request: http::Request<BodyWrapper<Bytes>>,
) -> Result<BytesResponse, instant_acme::Error> {
    let (parts, body) = request.into_parts();
    let Ok(body) = body.collect().await;
    let request = http::Request::from_parts(parts, body.to_bytes());
    let response = client::send(request)
        .await
        .map_err(|error| instant_acme::Error::Other(Box::new(error)))?;
    Ok(BytesResponse::from(response.map(Full::new)))
}

/// An account at an ACME directory.
pub(crate) struct Acme {
    account: Account,
}

impl fmt::Debug for Acme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Acme").finish_non_exhaustive()
    }
}

impl Acme {
    /// Returns the account of `key` at the directory `directory`, creating it if it does not
    /// exist. instant-acme signs the account's requests only with `key` in memory, so `key` is
    /// stored in the setting [`ACCOUNT`](crate::key::ACCOUNT).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Order`] if the directory cannot be reached or rejects the account.
    pub(crate) async fn new(
        directory: &str,
        key: PrivatePkcs8KeyDer<'static>,
    ) -> Result<Acme, Error> {
        let refused = failed("account refused");
        let signing = instant_acme::Key::from_pkcs8_der(key.clone_key()).map_err(&refused)?;
        let (account, _) = Account::builder_with_http(Box::new(Transport))
            .create_from_key((signing, PrivateKeyDer::Pkcs8(key)), directory.into())
            .await
            .map_err(refused)?;
        Ok(Acme { account })
    }

    /// Begins an order for the certificate of `name`, and returns it with the SHA-256 digest of
    /// the key authorization of its TLS-ALPN-01 challenge.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Order`] if the directory rejects the order or does not offer a
    /// TLS-ALPN-01 challenge.
    pub(crate) async fn order(&self, name: &str) -> Result<Pending, Error> {
        let identifiers = [Identifier::Dns(name.into())];
        let mut order = self
            .account
            .new_order(&NewOrder::new(&identifiers))
            .await
            .map_err(failed("order refused"))?;
        let digest = {
            let mut authorizations = order.authorizations();
            let authorization = authorizations
                .next()
                .await
                .ok_or(stopped("challenge", "no TLS-ALPN-01 challenge offered"))?;
            let mut authorization = authorization.map_err(failed("authorization unreadable"))?;
            let challenge = authorization.challenge(ChallengeType::TlsAlpn01);
            let authorized = challenge
                .ok_or(stopped("challenge", "no TLS-ALPN-01 challenge offered"))?
                .key_authorization();
            let digest = authorized.digest();
            <[u8; 32]>::try_from(digest.as_ref()).expect("a SHA-256 digest is 32 bytes")
        };
        Ok(Pending { order, digest })
    }
}

/// A begun order, and the digest that answers its challenge.
pub(crate) struct Pending {
    order: Order,
    digest: [u8; 32],
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("order", &self.order.url())
            .finish_non_exhaustive()
    }
}

impl Pending {
    /// Returns the SHA-256 digest of the key authorization of the order's TLS-ALPN-01 challenge.
    pub(crate) fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Marks the order's challenge as ready, so the response to the challenge must already be
    /// served, and returns the PEM chain of the certificate of `name` for `key` once it is issued.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Order`] if a request for the order fails, or the directory marks the
    /// order invalid. It polls the order until the certificate is issued; the caller sets a time
    /// limit.
    pub(crate) async fn finish(
        mut self,
        name: &str,
        key: &impl rcgen::SigningKey,
    ) -> Result<String, Error> {
        let mut authorizations = self.order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization.map_err(failed("authorization unreadable"))?;
            if authorization.status != AuthorizationStatus::Pending {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::TlsAlpn01)
                .ok_or(stopped("challenge", "no TLS-ALPN-01 challenge offered"))?;
            challenge
                .set_ready()
                .await
                .map_err(failed("challenge refused"))?;
        }
        loop {
            match self
                .order
                .refresh()
                .await
                .map_err(failed("order unreadable"))?
                .status
            {
                OrderStatus::Ready => break,
                OrderStatus::Invalid => return Err(stopped("order", "order invalid")),
                _ => locket::sleep(POLL).await,
            }
        }
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])
            .map_err(failed("certificate request"))?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let request = params
            .serialize_request(key)
            .map_err(failed("certificate request"))?;
        let finalized = self.order.finalize_csr(request.der()).await;
        finalized.map_err(failed("finalization refused"))?;
        loop {
            match self
                .order
                .certificate()
                .await
                .map_err(failed("certificate unreadable"))?
            {
                Some(chain) => return Ok(chain),
                None => locket::sleep(POLL).await,
            }
        }
    }
}

/// Returns an [`Error::Order`] for `step`, which failed for `reason`.
fn stopped(step: &'static str, reason: &str) -> Error {
    failed(step)(std::io::Error::other(reason.to_owned()))
}
