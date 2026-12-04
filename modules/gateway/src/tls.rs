//! TLS at the edge: the name a ClientHello asks for, and on 443 [`Certificates`], one per HTTP
//! ingress name by ACME.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Cursor};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use rustls::ServerConfig;
use rustls::server::Acceptor;
use tokio::io::{AsyncReadExt as _, Chain, Join};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_rustls_acme::acme::ACME_TLS_ALPN_NAME;
use tokio_rustls_acme::caches::DirCache;
use tokio_rustls_acme::{AcmeConfig, AcmeState};
use tracing::{info, warn};

use crate::DnsName;

/// The longest a client takes to send its ClientHello, or to complete its handshake.
pub(crate) const HANDSHAKE: Duration = Duration::from_secs(10);

/// The protocols an HTTPS connection speaks, in the edge's order of preference.
const PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// A connection whose first bytes were read for its ClientHello, which it reads again first.
pub(crate) type Replayed = Join<Chain<Cursor<Vec<u8>>, OwnedReadHalf>, OwnedWriteHalf>;

/// The TLS configuration of each name, by name.
pub(crate) type Configs = BTreeMap<DnsName, Arc<ServerConfig>>;

/// The edge's certificate of each HTTP ingress name, each obtained and renewed by its ACME
/// state (TLS-ALPN-01, answered on 443) while the gateway serves.
pub struct Certificates {
    configs: Configs,
    states: Vec<(DnsName, AcmeState<io::Error>)>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Certificates")
            .field(&self.configs.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Certificates {
    /// Returns the certificates of `names`, each from Let's Encrypt, kept below `cache` with the
    /// ACME account's key and read from there at start.
    #[must_use]
    #[allow(
        clippy::disallowed_methods,
        reason = "ACME on its crate's own provider and defaults"
    )]
    pub fn acme<'a>(names: impl IntoIterator<Item = &'a DnsName>, cache: &Path) -> Certificates {
        Certificates::new(names, |name| {
            AcmeConfig::new([name])
                .directory_lets_encrypt(true)
                .cache(DirCache::new(cache.to_owned()))
        })
    }

    /// Returns the certificates of `names`, each from a test CA of its own, with the roots that
    /// trust them: the ACME state loads each from its cache and reaches no directory.
    ///
    /// # Panics
    ///
    /// Panics if a test CA's certificate is no root.
    #[cfg(feature = "test-utils")]
    #[must_use]
    #[allow(
        clippy::disallowed_methods,
        reason = "ACME on its crate's own provider and defaults"
    )]
    pub fn test<'a>(
        names: impl IntoIterator<Item = &'a DnsName>,
    ) -> (Certificates, rustls::RootCertStore) {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;
        use tokio_rustls_acme::caches::TestCache;

        let mut roots = rustls::RootCertStore::empty();
        let certificates = Certificates::new(names, |name| {
            let cache = TestCache::new();
            let root = CertificateDer::from_pem_slice(cache.ca_pem().as_bytes());
            let root = root.expect("a test CA's certificate is PEM");
            roots.add(root).expect("a test CA's certificate is a root");
            AcmeConfig::new([name]).cache(cache)
        });
        (certificates, roots)
    }

    /// Returns the certificates of `names`, each by the ACME configuration `acme` gives it, on
    /// rustls's default provider.
    #[allow(
        clippy::disallowed_methods,
        reason = "TLS on rustls's default provider and key exchange groups"
    )]
    fn new<'a>(
        names: impl IntoIterator<Item = &'a DnsName>,
        mut acme: impl FnMut(&str) -> AcmeConfig<io::Error>,
    ) -> Certificates {
        // The process's provider, where the dependency graph enables more than one.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let mut configs = BTreeMap::new();
        let mut states = Vec::new();
        for name in names {
            let state = acme(name.as_str()).state();
            let mut config = ServerConfig::builder()
                .with_no_client_auth()
                .with_cert_resolver(state.resolver());
            config.alpn_protocols = PROTOCOLS.map(<[u8]>::to_vec).to_vec();
            config.alpn_protocols.push(ACME_TLS_ALPN_NAME.to_vec());
            configs.insert(name.clone(), Arc::new(config));
            states.push((name.clone(), state));
        }
        Certificates { configs, states }
    }

    /// Returns each name's TLS configuration, and each name's ACME state.
    pub(crate) fn into_parts(self) -> (Configs, Vec<(DnsName, AcmeState<io::Error>)>) {
        (self.configs, self.states)
    }
}

/// Completes the handshake of `stream` within [`HANDSHAKE`] by `config`, returning `None` for a
/// TLS-ALPN-01 validation, which the handshake itself answered.
///
/// # Errors
///
/// An I/O error for a handshake that fails or takes too long.
pub(crate) async fn accept(
    config: Arc<ServerConfig>,
    stream: Replayed,
) -> io::Result<Option<TlsStream<Replayed>>> {
    let accepted = tokio::time::timeout(HANDSHAKE, TlsAcceptor::from(config).accept(stream)).await;
    let tls = accepted.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let validation = tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN_NAME);
    Ok((!validation).then_some(tls))
}

/// Reads `tcp`'s ClientHello within [`HANDSHAKE`], returning the name it asks for in lowercase,
/// if any, and the connection, which reads what was read again before the rest.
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
                    let hello = accepted.client_hello();
                    return Ok(hello.server_name().map(str::to_ascii_lowercase));
                }
                Ok(None) => {}
                Err((error, _)) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            }
        }
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    Ok((name, replay(read, reader, writer)))
}

/// Returns `tcp` as a [`Replayed`] connection that has read nothing.
pub(crate) fn unread(tcp: TcpStream) -> Replayed {
    let (reader, writer) = tcp.into_split();
    replay(Vec::new(), reader, writer)
}

/// Returns the connection of `reader` and `writer` that reads `read` first.
fn replay(read: Vec<u8>, reader: OwnedReadHalf, writer: OwnedWriteHalf) -> Replayed {
    tokio::io::join(Cursor::new(read).chain(reader), writer)
}

/// Obtains `name`'s certificate by its ACME `state`, and renews it, while polled: each step
/// logged, a failed order retried on the state's own backoff.
pub(crate) async fn obtain(name: DnsName, mut state: AcmeState<io::Error>) {
    while let Some(event) = state.next().await {
        match event {
            Ok(done) => info!(%name, ?done, "certificate"),
            Err(error) => warn!(%name, %error, "failed to obtain certificate"),
        }
    }
}
