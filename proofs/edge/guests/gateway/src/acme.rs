//! ACME (RFC 8555) by instant-acme, its requests sent through `wasi:http/client`, its
//! authorizations answered by TLS-ALPN-01 (RFC 8737).

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, Error, HttpClient,
    Identifier, NewAccount, NewOrder, OrderStatus,
};
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};

use crate::tls::{self, Certificates};

/// instant-acme's transport: `wasi:http/client`.
struct Client;

impl HttpClient for Client {
    fn request(
        &self,
        request: http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        Box::pin(Unthreaded(async move {
            let other = |error: String| Error::Other(error.into());
            let request =
                http_into_wasi_request(request).map_err(|code| other(format!("{code:?}")))?;
            let response = wasip3::http::client::send(request).await;
            let response = response.map_err(|code| other(format!("{code:?}")))?;
            let response =
                http_from_wasi_response(response).map_err(|code| other(format!("{code:?}")))?;
            let (parts, body) = response.into_parts();
            let body = body
                .collect()
                .await
                .map_err(|code| other(format!("{code:?}")))?;
            let response = http::Response::from_parts(parts, Full::new(body.to_bytes()));
            Ok(BytesResponse::from(response))
        }))
    }
}

/// A future the guest's one thread polls, which instant-acme asks to be `Send`.
struct Unthreaded<F>(F);

// SAFETY: a wasm32 guest has one thread; the future never leaves it.
unsafe impl<F> Send for Unthreaded<F> {}

impl<F: Future> Future for Unthreaded<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: the field is pinned with its wrapper and never moved out.
        unsafe { self.map_unchecked_mut(|this| &mut this.0) }.poll(cx)
    }
}

/// Waits a quarter of a second, by `wasi:clocks`.
async fn pause() {
    wasip3::clocks::monotonic_clock::wait_for(250_000_000).await;
}

/// Orders a certificate for `domain` from `directory`, answering its TLS-ALPN-01 challenge through
/// `certificates`, which serves the certificate for `domain` once issued; returns its chain's PEM.
pub async fn order(
    directory: String,
    domain: String,
    certificates: &Certificates,
) -> Result<String, String> {
    let acme = |error: Error| error.to_string();
    let account = NewAccount {
        contact: &[],
        terms_of_service_agreed: true,
        only_return_existing: false,
    };
    let (account, _) = Account::builder_with_http(Box::new(Client))
        .create(&account, directory, None)
        .await
        .map_err(acme)?;
    let identifiers = [Identifier::Dns(domain.clone())];
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(acme)?;

    let mut authorizations = order.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization.map_err(acme)?;
        if authorization.status == AuthorizationStatus::Valid {
            continue;
        }
        let mut challenge = authorization
            .challenge(ChallengeType::TlsAlpn01)
            .ok_or("the authorization offers no TLS-ALPN-01 challenge")?;
        let digest = challenge.key_authorization().digest();
        let answer = tls::challenge(&domain, digest.as_ref())?;
        certificates
            .challenges
            .lock()
            .unwrap()
            .insert(domain.clone(), answer);
        challenge.set_ready().await.map_err(acme)?;
    }

    loop {
        match order.refresh().await.map_err(acme)?.status {
            OrderStatus::Ready => break,
            OrderStatus::Invalid => return Err("the order is invalid".into()),
            _ => pause().await,
        }
    }
    certificates.challenges.lock().unwrap().remove(&domain);
    let key = order.finalize().await.map_err(acme)?;
    let chain = loop {
        match order.certificate().await.map_err(acme)? {
            Some(chain) => break chain,
            None => pause().await,
        }
    };
    let certified = tls::certified(&chain, &key)?;
    certificates.named.lock().unwrap().insert(domain, certified);
    Ok(chain)
}
