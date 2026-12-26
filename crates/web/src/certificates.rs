//! The certificates of the public names.

use std::{collections::BTreeMap, io, path::Path, sync::Arc};

use futures::{StreamExt, future::join_all};
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs::default_provider,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_acme::{AcmeConfig, ResolvesServerCertAcme, UseChallenge, caches::DirCache};
use tokio::{fs, sync::watch};
use tokio_rustls::TlsAcceptor;

use crate::{Web, routes};

/// The orders of certificates by their names. An order has the certificate once it is issued.
pub(crate) type Orders = BTreeMap<String, Arc<ResolvesServerCertAcme>>;

#[derive(Debug)]
struct Resolver(watch::Receiver<Orders>);

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let order = self.0.borrow().get(&hello.server_name()?.to_ascii_lowercase()).cloned();
        order?.resolve(hello)
    }
}

/// Returns the server side of TLS, which presents the certificates of `orders`.
pub(crate) fn tls(orders: watch::Receiver<Orders>) -> TlsAcceptor {
    let server = ServerConfig::builder_with_provider(Arc::new(default_provider()));
    let server = server.with_safe_default_protocol_versions();
    let server = server.expect("the provider supports the default versions");
    Arc::new(server.with_no_client_auth().with_cert_resolver(Arc::new(Resolver(orders)))).into()
}

/// The directory of `security.acme` in NixOS with the answers to challenges.
const WEBROOT: &str = "/var/lib/acme/acme-challenge/.well-known/acme-challenge";

/// Returns an order of the certificate `name` from Let's Encrypt.
pub(crate) fn lets_encrypt(name: &str) -> AcmeConfig<io::Error> {
    AcmeConfig::new_with_provider([name], Arc::new(default_provider()))
        .cache(DirCache::new("/var/lib/locket/certificates"))
        .directory_lets_encrypt(true)
}

impl Web {
    // r[certificate.renewed]
    /// Obtains and renews the certificates of the public addresses. Does not return.
    pub(crate) async fn obtain_certificates(&self, order: impl Fn(&str) -> AcmeConfig<io::Error>) {
        let mut state = self.state.clone();
        loop {
            let names = routes::names(&state.borrow().declared);
            // One order for each name, so that a name without a DNS record does not delay another.
            let order = |name: &String| {
                (name.clone(), order(name).challenge_type(UseChallenge::Http01).state())
            };
            let orders = names.iter().map(order).collect::<Vec<_>>();
            let resolvers = orders.iter().map(|(name, order)| (name.clone(), order.resolver()));
            self.orders.send_replace(resolvers.collect());
            let events = orders.into_iter().map(|(name, mut order)| async move {
                while let Some(event) = order.next().await {
                    if let Err(error) = event {
                        tracing::warn!("no new certificate for `{name}`: {error}");
                    }
                }
            });
            tokio::select! {
                _ = join_all(events), if !names.is_empty() => {}
                _ = state.wait_for(|state| routes::names(&state.declared) != names) => {}
            }
        }
    }

    /// Returns the answer to the challenge `http-01` with a token, for a certificate of this host.
    pub(crate) async fn proof(&self, token: &str) -> Option<Vec<u8>> {
        let mut orders = self.orders.borrow().clone().into_values();
        if let Some(proof) = orders.find_map(|order| order.get_http_01_key_auth(token)) {
            return Some(proof.into());
        }
        fs::read(Path::new(WEBROOT).join(Path::new(token).file_name()?)).await.ok()
    }
}
