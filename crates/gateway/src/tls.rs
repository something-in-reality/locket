//! TLS at the gateway: the name a ClientHello asks for, and on port 443 a certificate per app
//! domain by ACME, chosen by that name.

use std::collections::BTreeMap;
use std::io::{self, Cursor};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use rustls::pki_types::DnsName;
use rustls::server::Acceptor;
use rustls::{DEFAULT_VERSIONS, ServerConfig};
use tokio::io::{AsyncReadExt as _, Chain, Join};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_rustls_acme::acme::ACME_TLS_ALPN_NAME;
use tokio_rustls_acme::{AcmeConfig, AcmeState};
use tracing::{info, warn};

use crate::error::{Error, Result};

/// The longest a client takes to complete its handshake.
pub(crate) const HANDSHAKE: Duration = Duration::from_secs(10);

/// The ALPN protocols an application connection speaks, in the server's order of preference.
const PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// The TLS configuration of each domain, whose certificate its ACME state keeps.
#[derive(Debug, Clone)]
pub(crate) struct Certificates {
    configs: Arc<BTreeMap<String, Arc<ServerConfig>>>,
}

/// A domain with the ACME state that obtains its certificate.
pub(crate) type Acme = (String, AcmeState<io::Error>);

/// A connection whose first bytes were read for its ClientHello, which it reads again first.
pub(crate) type Replayed = Join<Chain<Cursor<Vec<u8>>, OwnedReadHalf>, OwnedWriteHalf>;

/// A TLS connection accepted on port 443: an application's, at its domain, or none, a
/// TLS-ALPN-01 validation the acceptor answered.
pub(crate) type Accepted = Option<(TlsStream<Replayed>, String)>;

/// Reads `tcp`'s ClientHello within [`HANDSHAKE`], returning the name it asks for, if any, and
/// the connection, which reads what was read again before the rest.
///
/// # Errors
///
/// An I/O error for a connection that ends, takes too long, or opens with no ClientHello.
pub(crate) async fn hello(tcp: TcpStream) -> io::Result<(Option<String>, Replayed)> {
    let (mut reader, writer) = tcp.into_split();
    let mut read = Vec::new();
    let mut acceptor = Acceptor::default();
    let name = tokio::time::timeout(HANDSHAKE, async {
        loop {
            let start = read.len();
            if reader.read_buf(&mut read).await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            let mut unread = &read[start..];
            while !unread.is_empty() {
                acceptor.read_tls(&mut unread)?;
            }
            match acceptor.accept() {
                Ok(Some(accepted)) => {
                    return Ok(accepted.client_hello().server_name().map(str::to_owned));
                }
                Ok(None) => {}
                Err((error, _)) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            }
        }
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let replayed = tokio::io::join(Cursor::new(read).chain(reader), writer);
    Ok((name, replayed))
}

impl Certificates {
    /// Returns the configuration of each of `domains`, each from the ACME configuration
    /// `acme` gives it, with the ACME state of each, which [`obtain`] drives.
    ///
    /// # Errors
    ///
    /// [`Error::Domain`] for a domain that is no DNS name.
    pub(crate) fn new<'a>(
        domains: impl IntoIterator<Item = &'a String>,
        acme: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) -> Result<(Certificates, Vec<Acme>)> {
        let mut configs = BTreeMap::new();
        let mut states = Vec::new();
        for domain in domains {
            DnsName::try_from(domain.clone()).map_err(|source| Error::Domain {
                domain: domain.clone(),
                source,
            })?;
            let state = acme(domain).state();
            let mut config = ServerConfig::builder_with_provider(state.crypto_provider())
                .with_protocol_versions(DEFAULT_VERSIONS)
                .expect("the ACME client's provider serves TLS 1.2 and 1.3")
                .with_no_client_auth()
                .with_cert_resolver(state.resolver());
            config.alpn_protocols = PROTOCOLS.map(<[u8]>::to_vec).to_vec();
            config.alpn_protocols.push(ACME_TLS_ALPN_NAME.to_vec());
            configs.insert(domain.clone(), Arc::new(config));
            states.push((domain.clone(), state));
        }
        let certificates = Certificates {
            configs: Arc::new(configs),
        };
        Ok((certificates, states))
    }

    /// Returns whether a certificate is configured for `domain`.
    pub(crate) fn serves(&self, domain: &str) -> bool {
        self.configs.contains_key(domain)
    }

    /// Completes the handshake of `tcp`, as [`hello`] returns it, within [`HANDSHAKE`] with the
    /// configuration of the domain its ClientHello names: a validation's connection, ALPN
    /// `acme-tls/1` alone, ends once its handshake has answered it.
    ///
    /// # Errors
    ///
    /// An I/O error for a handshake that fails or takes too long, and
    /// [`io::ErrorKind::NotFound`] for a ClientHello that names no domain served here.
    pub(crate) async fn accept(&self, tcp: Replayed) -> io::Result<Accepted> {
        let handshake = async {
            let start = LazyConfigAcceptor::new(Acceptor::default(), tcp).await?;
            let named = start.client_hello().server_name().map(str::to_owned);
            let Some((domain, config)) =
                named.and_then(|name| Some((name.clone(), self.configs.get(&name)?.clone())))
            else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            let tls = start.into_stream(config).await?;
            let validation = tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN_NAME);
            Ok((!validation).then_some((tls, domain)))
        };
        tokio::time::timeout(HANDSHAKE, handshake)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

/// Obtains `domain`'s certificate by its ACME `state`, and renews it, while polled: each step is
/// logged, a failed order retried on the state's own backoff.
pub(crate) async fn obtain(domain: String, mut state: AcmeState<io::Error>) {
    while let Some(event) = state.next().await {
        match event {
            Ok(done) => info!(%domain, ?done, "certificate"),
            Err(error) => warn!(%domain, %error, "failed to obtain a certificate"),
        }
    }
}
