//! ACME (RFC 8555) by instant-acme, its requests sent through `wasi:http/client`, its
//! authorizations answered by TLS-ALPN-01 (RFC 8737).
//!
//! An order is begun ([`Acme::order`]), its challenge's digest published for every edge to
//! answer, and then finished ([`Pending::finish`]).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use futures::channel::oneshot;
use http_body_util::{BodyExt as _, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, NewOrder, Order, OrderStatus,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use wasip3::clocks::monotonic_clock;
use wasip3::http::client;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use crate::Error;
use crate::plan::LEASE;

/// How long to wait between two polls of an order, in nanoseconds.
const POLL: u64 = 1_000_000_000;

/// instant-acme's transport: `wasi:http/client`.
///
/// instant-acme asks for a `Send` future, which a request of a component is not: the request is
/// a task of the component's own, and the future waits for its response.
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

/// Sends `request` through `wasi:http/client`, and returns its response with its whole body.
async fn send(
    request: http::Request<BodyWrapper<Bytes>>,
) -> Result<BytesResponse, instant_acme::Error> {
    let failed = |code: wasip3::http::types::ErrorCode| {
        instant_acme::Error::Other(format!("request failed: {code:?}").into())
    };
    let request = http_into_wasi_request(request).map_err(failed)?;
    let response = client::send(request).await.map_err(failed)?;
    let (parts, body) = http_from_wasi_response(response)
        .map_err(failed)?
        .into_parts();
    let body = body.collect().await.map_err(failed)?.to_bytes();
    Ok(BytesResponse::from(http::Response::from_parts(
        parts,
        Full::new(body),
    )))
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
    /// Returns the account of `key` at the directory `directory`, created where it has none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Acme`] where the directory cannot be reached or refuses the account.
    pub(crate) async fn new(
        directory: &str,
        key: PrivatePkcs8KeyDer<'static>,
    ) -> Result<Acme, Error> {
        let refused = |source| Error::Acme {
            step: "account refused",
            source,
        };
        let signing = instant_acme::Key::from_pkcs8_der(key.clone_key()).map_err(refused)?;
        let (account, _) = Account::builder_with_http(Box::new(Transport))
            .create_from_key((signing, PrivateKeyDer::Pkcs8(key)), directory.into())
            .await
            .map_err(refused)?;
        Ok(Acme { account })
    }

    /// Begins the order of the certificate of `name`: returns it with the SHA-256 digest of its
    /// TLS-ALPN-01 challenge's key authorization.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Acme`] where the directory refuses the order, and [`Error::Unoffered`]
    /// where it offers no TLS-ALPN-01 challenge.
    pub(crate) async fn order(&self, name: &str) -> Result<Pending, Error> {
        let identifiers = [Identifier::Dns(name.into())];
        let mut order = self
            .account
            .new_order(&NewOrder::new(&identifiers))
            .await
            .map_err(|source| Error::Acme {
                step: "order refused",
                source,
            })?;
        let digest = {
            let mut authorizations = order.authorizations();
            let authorization = authorizations.next().await.ok_or(Error::Unoffered)?;
            let mut authorization = authorization.map_err(|source| Error::Acme {
                step: "authorization unreadable",
                source,
            })?;
            let challenge = authorization.challenge(ChallengeType::TlsAlpn01);
            let authorized = challenge.ok_or(Error::Unoffered)?.key_authorization();
            let digest = authorized.digest();
            <[u8; 32]>::try_from(digest.as_ref()).expect("a SHA-256 digest is 32 bytes")
        };
        Ok(Pending { order, digest })
    }
}

/// An order begun, and the digest its challenge is answered with.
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

    /// Sets the order's challenge ready, which the answer must be served by then, and returns the
    /// chain of the certificate of `name` for its private `key`, as PEM, once issued.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Acme`] where a request of the order fails, [`Error::Invalid`] where the
    /// directory finds the order invalid, and [`Error::Timeout`] where it takes longer than
    /// [`LEASE`].
    pub(crate) async fn finish(
        mut self,
        name: &str,
        key: &PrivatePkcs8KeyDer<'static>,
    ) -> Result<String, Error> {
        let deadline = monotonic_clock::now() + LEASE * 1_000_000_000;
        let failed = |step| move |source| Error::Acme { step, source };
        let mut authorizations = self.order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization.map_err(failed("authorization unreadable"))?;
            if authorization.status != AuthorizationStatus::Pending {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::TlsAlpn01)
                .ok_or(Error::Unoffered)?;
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
                OrderStatus::Invalid => return Err(Error::Invalid),
                _ => pause(deadline).await?,
            }
        }
        let pair = rcgen::KeyPair::try_from(key).map_err(Error::Request)?;
        let mut params =
            rcgen::CertificateParams::new(vec![name.to_owned()]).map_err(Error::Request)?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let request = params.serialize_request(&pair).map_err(Error::Request)?;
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
                None => pause(deadline).await?,
            }
        }
    }
}

/// Waits [`POLL`], by `wasi:clocks`.
///
/// # Errors
///
/// Returns [`Error::Timeout`] where `deadline`, a mark of the monotonic clock, has passed.
async fn pause(deadline: u64) -> Result<(), Error> {
    if monotonic_clock::now() >= deadline {
        return Err(Error::Timeout);
    }
    monotonic_clock::wait_for(POLL).await;
    Ok(())
}
