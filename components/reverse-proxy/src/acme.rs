//! ACME (RFC 8555) by instant-acme, its requests sent through `wasi:http/client`, its
//! authorizations answered by TLS-ALPN-01 (RFC 8737).

use std::future::Future;
use std::pin::Pin;

use anyhow::{Context as _, anyhow, bail};
use bytes::Bytes;
use futures::channel::oneshot;
use http_body_util::{BodyExt as _, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, Key, NewOrder, OrderStatus,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use wasip3::clocks::monotonic_clock;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use crate::reconcile::LEASE;

/// How long to wait between two polls of an order.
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
            let ended = || instant_acme::Error::Other("request ended without a response".into());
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
    let response = wasip3::http::client::send(request).await.map_err(failed)?;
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

impl std::fmt::Debug for Acme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Acme").finish_non_exhaustive()
    }
}

impl Acme {
    /// Returns the account of `key` at the directory `directory`, created where it has none.
    ///
    /// # Errors
    ///
    /// Returns an error where the directory cannot be reached or refuses the account.
    pub(crate) async fn new(
        directory: &str,
        key: PrivatePkcs8KeyDer<'static>,
    ) -> anyhow::Result<Acme> {
        let signing = Key::from_pkcs8_der(key.clone_key()).context("invalid account key")?;
        let (account, _) = Account::builder_with_http(Box::new(Transport))
            .create_from_key((signing, PrivateKeyDer::Pkcs8(key)), directory.into())
            .await
            .context("account refused")?;
        Ok(Acme { account })
    }

    /// Orders the certificate of `name` for its private `key`, answering each authorization's
    /// TLS-ALPN-01 challenge by `answer`, which is called with the SHA-256 digest of its key
    /// authorization before the challenge is set ready. Returns the certificate's chain, as PEM.
    ///
    /// # Errors
    ///
    /// Returns an error where the order fails, `answer` does, or it takes longer than [`LEASE`].
    pub(crate) async fn order(
        &self,
        name: &str,
        key: &PrivatePkcs8KeyDer<'static>,
        mut answer: impl AsyncFnMut([u8; 32]) -> anyhow::Result<()>,
    ) -> anyhow::Result<String> {
        let deadline = monotonic_clock::now() + LEASE.as_nanos() as u64;
        let identifiers = [Identifier::Dns(name.into())];
        let mut order = self
            .account
            .new_order(&NewOrder::new(&identifiers))
            .await
            .context("order refused")?;

        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization.context("authorization unreadable")?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::TlsAlpn01)
                .ok_or_else(|| anyhow!("no TLS-ALPN-01 challenge offered"))?;
            let digest = challenge.key_authorization().digest();
            let digest = <[u8; 32]>::try_from(digest.as_ref()).context("digest not SHA-256")?;
            answer(digest).await?;
            challenge.set_ready().await.context("challenge refused")?;
        }

        loop {
            match order.refresh().await.context("order unreadable")?.status {
                OrderStatus::Ready => break,
                OrderStatus::Invalid => bail!("order invalid"),
                _ => pause(deadline).await?,
            }
        }
        let pair = rcgen::KeyPair::try_from(key).context("invalid certificate key")?;
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let request = params
            .serialize_request(&pair)
            .context("request unsigned")?;
        order
            .finalize_csr(request.der())
            .await
            .context("finalization refused")?;
        loop {
            match order
                .certificate()
                .await
                .context("certificate unreadable")?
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
/// Returns an error where `deadline`, a mark of the monotonic clock, has passed.
async fn pause(deadline: u64) -> anyhow::Result<()> {
    if monotonic_clock::now() >= deadline {
        bail!("order timed out");
    }
    monotonic_clock::wait_for(POLL).await;
    Ok(())
}
